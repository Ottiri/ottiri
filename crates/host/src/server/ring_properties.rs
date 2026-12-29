//! Properties of this Host's membership that fixed bugs left behind.

use super::super::adoption::{Standalone, StandaloneRecoveryState as S, StandaloneRecoveryStatus};
use super::super::companion::idle_for_set_aside;
use super::super::property_kit::{bench, few};
use super::super::standalone_journal::{
    earlier_pairing, refuse_unresolved_standalone, EarlierPairing, StandaloneJournal,
};
use super::*;
use ottiri_core::local_ipc::RequestBudget;
use ottiri_protocol::ring::companion::{CompanionProposal, ConsentTranscript};
use ottiri_protocol::ring::pairing::adoption::{AdoptionIntent, JoinTarget, PublicIdentity};
use ottiri_protocol::ring::{b64, testing, SignedRoster};
use proptest::prelude::*;
use std::cell::Cell;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::OnceLock;

/// Nothing listens there; the Relay plays no part.
const URL: &str = "ws://127.0.0.1:9";

fn new() -> DeviceKeys {
    DeviceKeys::generate().unwrap()
}

fn chain(v: &[SignedRoster]) -> RosterChain {
    RosterChain::from_chain(v.to_vec()).unwrap()
}

fn budget() -> RequestBudget {
    RequestBudget::for_operation(Instant::now() + Duration::from_secs(20), Arc::default())
}

fn ring(dir: PathBuf) -> Ring {
    let second = Duration::from_secs(1);
    let ring = Ring::new(dir, second, RingTimeouts::default(), second);
    ring.identity().unwrap();
    ring
}

/// Every file of the Store with what is in it.
fn files(store: &Store) -> BTreeMap<String, Vec<u8>> {
    let all = fs::read_dir(&store.dir).unwrap().map(|e| e.unwrap());
    all.map(|e| {
        (
            e.file_name().into_string().unwrap(),
            fs::read(e.path()).unwrap(),
        )
    })
    .collect()
}

const LONG: usize = 5;

/// The histories of two Rings: one, the same with other versions after its second, and another.
fn histories() -> &'static [Vec<SignedRoster>; 3] {
    static ALL: OnceLock<[Vec<SignedRoster>; 3]> = OnceLock::new();
    ALL.get_or_init(|| {
        let grow = |mut v: Vec<SignedRoster>, desk: &DeviceKeys| {
            while v.len() < LONG {
                v.push(testing::enroll_other(
                    v.last().unwrap(),
                    desk,
                    v.len() as u64 + 1,
                ));
            }
            v
        };
        let (desk, other) = (new(), new());
        let one = grow(vec![testing::computer(URL, 1, &desk, &new())], &desk);
        let fork = grow(one[..2].to_vec(), &desk);
        let foreign = grow(vec![testing::computer(URL, 1, &other, &new())], &other);
        [one, fork, foreign]
    })
}

/// A Ring's history `0..3` and how much of it.
fn seen() -> impl Strategy<Value = (usize, usize)> {
    (prop::sample::select(vec![0usize, 0, 0, 1, 2]), 1..=LONG)
}

/// What is in force after `next` is learned by one that has `now`: never an older history,
/// another version of a known one, or another Ring.
fn settled(now: Option<(usize, usize)>, next: (usize, usize)) -> (usize, usize) {
    let all = histories();
    match now {
        Some((r, n)) if !all[next.0][..next.1].starts_with(&all[r][..n]) => (r, n),
        _ => next,
    }
}

proptest! {
    #![proptest_config(few(48))]
    /// Bug: with two processes at one Store an older history came back, or another version of a
    /// known one replaced it, and removed devices were trusted again.
    #[test]
    fn a_stored_history_only_grows(steps in prop::collection::vec(seen(), 1..10)) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("ring"));
        store.ensure_dir().unwrap();
        let mut now = None;
        for next in steps {
            let saved = store.save_chain(&chain(&histories()[next.0][..next.1]));
            let want = settled(now, next);
            let want_chain = chain(&histories()[want.0][..want.1]);
            prop_assert!(saved.write_error.is_none());
            prop_assert!(saved.trusted == want_chain);
            let known = histories()[want.0][..want.1].starts_with(&histories()[next.0][..next.1]);
            prop_assert_eq!(saved.conflict.is_some(), !known);
            prop_assert!(store.read_chain().unwrap() == Some(want_chain));
            now = Some(want);
        }
    }

    /// Bug: a late report of a connection that had been given up brought back the Ring this
    /// computer had left, or an older head, and Peers were judged by it.
    #[test]
    fn a_late_report_of_the_relay_changes_nothing(
        steps in prop::collection::vec(
            prop_oneof![
                4 => (seen(), prop::bool::weighted(0.3)).prop_map(Some),
                1 => Just(None),
            ],
            1..10,
        ),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let ring = ring(dir.path().join("ring"));
        let told = Arc::new(Mutex::new(0));
        let count = told.clone();
        ring.set_on_members(Arc::new(move |_| *count.lock().unwrap() += 1));
        let pair = ring.hub.pair(Arc::new(new()));
        // Of which Ring this computer was last a member, if of none now.
        let (mut now, mut left) = (None::<(usize, usize)>, None);
        for s in steps {
            let before = *told.lock().unwrap();
            let Some((next, retired)) = s else {
                ring.identity().unwrap();
                ring.set_aside(&budget(), None, |_, _| Ok(()), |_| Ok(())).unwrap();
                left = now.take().map(|(r, _)| usize::from(r == 2)).or(left);
                prop_assert!(ring.persist.chain.lock().unwrap().is_none());
                prop_assert!(ring.persist.store.read_chain().unwrap().is_none());
                continue;
            };
            let gen = ring.persist.gen.load(Ordering::SeqCst).wrapping_sub(u64::from(retired));
            let events = Events {
                persist: ring.persist.clone(),
                gen,
                pair: pair.clone(),
                removal_signal: Arc::default(),
                connector: Arc::default(),
            };
            events.roster(&chain(&histories()[next.0][..next.1]));
            prop_assert_eq!(*told.lock().unwrap() - before, i32::from(!retired));
            let family = usize::from(next.0 == 2);
            if !retired && (now.is_some() || left != Some(family)) {
                now = Some(settled(now, next));
            }
            let want = now.map(|(r, n)| chain(&histories()[r][..n]));
            prop_assert!(*ring.persist.chain.lock().unwrap() == want);
            prop_assert!(ring.persist.store.read_chain().unwrap() == want);
        }
    }
}

/// What is shown as the reason to give a membership up.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Evidence {
    None,
    /// What this Host knows already, or less.
    Known,
    /// Newer, and this Host is still in it.
    Newer,
    /// Newer, and another device is removed.
    OtherRemoved,
    Removed,
    /// The removal and what came after it.
    RemovedLong,
    /// A removal of this Host from another Ring.
    Foreign,
}

proptest! {
    #![proptest_config(few(48))]
    /// Bug: a computer gave its membership up on the word of the Relay or on evidence of another
    /// Ring; one that was offline when it was removed could never leave; and evidence that came
    /// late took away a newer membership. Whatever it does, it does wholly or not at all.
    #[test]
    fn only_a_signed_removal_ends_a_membership(
        evidence in prop::sample::select(vec![
            Evidence::None, Evidence::Known, Evidence::Newer, Evidence::OtherRemoved,
            Evidence::Removed, Evidence::Removed, Evidence::RemovedLong, Evidence::Foreign,
        ]),
        alone: bool, stored in 0usize..4, held in 0usize..4, busy in prop::bool::weighted(0.15),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let ring = ring(dir.path().join("ring"));
        let store = &ring.persist.store;
        let own = store.load_keys().unwrap().unwrap();
        let build = |alone: bool| {
            let (one, two, else_) = (new(), new(), new());
            let of_one = if alone { &else_ } else { &own };
            let mut v = vec![testing::genesis(URL, 1, &[
                &[("one", Role::Desktop, &one), ("one's Daemon", Role::Daemon, of_one)],
                &[("two", Role::Desktop, &two), ("two's Daemon", Role::Daemon, &new())],
            ])];
            if alone {
                v.push(testing::enroll(&v[0], &one, 2, &[("host", Role::Daemon, &own)]));
            } else {
                v.push(testing::enroll_other(&v[0], &one, 2));
            }
            v.push(testing::enroll_other(&v[1], &two, 3));
            (one, two, v)
        };
        let (one, two, v) = build(alone);
        let removed = testing::remove(&v[2], &two, 4, &own.sign_key());
        let mut all = v.clone();
        all.push(removed.clone());
        // What this Host has: nothing, two versions of its membership, or its removal.
        let known = [None, Some(chain(&v[..2])), Some(chain(&v)), Some(chain(&all))];
        if let Some(c) = &known[stored] {
            store.write_chain(c).unwrap();
        }
        *ring.persist.chain.lock().unwrap() = known[held].clone();
        write_private(&store.dir.join("companion.json"), b"{}").unwrap();
        let shown = match evidence {
            Evidence::None => None,
            Evidence::Known => Some(chain(&v[..2])),
            Evidence::Newer => Some(chain(&[v.clone(), vec![testing::enroll_other(&v[2], &two, 4)]].concat())),
            Evidence::OtherRemoved => {
                let phone = v[2].roster().members.last().unwrap().sign_key;
                Some(chain(&[v.clone(), vec![testing::remove(&v[2], &two, 4, &phone)]].concat()))
            }
            Evidence::Removed => Some(chain(&all)),
            Evidence::RemovedLong => {
                Some(chain(&[all.clone(), vec![testing::enroll_other(&removed, &two, 5)]].concat()))
            }
            Evidence::Foreign => {
                let (_, two, mut v) = build(alone);
                v.push(testing::remove(&v[2], &two, 4, &own.sign_key()));
                Some(chain(&v))
            }
        };
        let told = Arc::new(AtomicU64::new(0));
        let count = told.clone();
        ring.set_on_aside(Arc::new(move || { count.fetch_add(1, Ordering::SeqCst); }));
        let before = files(store);
        let member = |n: usize| n == 1 || n == 2;
        let proven = matches!(evidence, Evidence::Removed | Evidence::RemovedLong);
        let may = !busy && (proven || !member(stored) && !member(held));
        let check = |_: &Store, _: &DeviceKeys| if busy { Err("busy".into()) } else { Ok(()) };
        let done = ring.set_aside(&budget(), shown.as_ref(), check, |_| Ok(()));
        prop_assert_eq!(done.is_ok(), may, "{:?}", done);
        prop_assert_eq!(told.load(Ordering::SeqCst), u64::from(may));
        if !may {
            prop_assert!(files(store) == before);
            prop_assert!(*ring.persist.chain.lock().unwrap() == known[held]);
            return Ok(());
        }
        prop_assert!(ring.persist.chain.lock().unwrap().is_none());
        prop_assert!(store.read_chain().unwrap().is_none());
        prop_assert!(store.load_keys().unwrap().is_none());
        prop_assert!(!companion_registered(&store.dir));
        // What is kept is the removal, not the membership that was stored.
        for (name, bytes) in files(store) {
            if name.starts_with("roster.json.removed-") {
                let kept: RosterFile = serde_json::from_slice(&bytes).unwrap();
                let kept = RosterChain::from_tokens(&kept.rosters).unwrap();
                prop_assert!(kept.member(&own.sign_key()).is_none());
                prop_assert!(alone || kept.member(&one.sign_key()).is_none());
            }
        }
    }

    /// Bug: a crash while the identity was reset left some of its files, and the next start used
    /// the old keys or the old registration. However often it is cut short, the end is the same.
    #[test]
    fn a_reset_that_was_cut_short_is_finished(
        there in prop::collection::vec(any::<bool>(), RESET_FILES.len()),
        cuts in prop::collection::vec(0..=RESET_FILES.len(), 0..4),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("ring"));
        store.ensure_dir().unwrap();
        for (name, there) in RESET_FILES.iter().zip(&there) {
            if *there {
                write_private(&store.dir.join(name), name.as_bytes()).unwrap();
            }
        }
        write_reset_obligation(&store, 7).unwrap();
        for cut in cuts {
            complete_pending_reset_until(&store, Some(cut)).unwrap();
        }
        let _ = complete_pending_reset(&store).unwrap();
        let want: BTreeMap<_, _> = RESET_FILES.iter().zip(&there).filter(|(_, there)| **there)
            .map(|(name, _)| (format!("{name}.removed-7"), name.as_bytes().to_vec()))
            .collect();
        prop_assert!(files(&store) == want);
        prop_assert!(!complete_pending_reset(&store).unwrap());
    }

    /// Bug: a file of the Store that was far too large was read whole, and one that others could
    /// read stayed so. A link, a folder or a pipe under its name is never followed.
    #[cfg(unix)]
    #[test]
    fn a_private_file_is_read_only_as_one(
        what in 0usize..8, kind in 0usize..5, over in 0u64..3, mode in 0u32..0o100,
    ) {
        let kind = [
            PrivateRingFile::Keys, PrivateRingFile::RosterHistory, PrivateRingFile::PushRegistrations,
            PrivateRingFile::CompanionPolicy, PrivateRingFile::StandaloneJournal,
        ][kind];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        let real = dir.path().join("real");
        fs::write(&real, b"x").unwrap();
        let mut size = 100;
        match what {
            0 => {}
            1 => std::os::unix::fs::symlink(&real, &path).unwrap(),
            2 => fs::create_dir(&path).unwrap(),
            3 => {
                let name = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
                // SAFETY: a path in this test's own folder.
                prop_assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
            }
            _ => {
                // The keys' limit is small enough to come up to it.
                let max = kind.maximum() as u64;
                if what > 5 { size = max + over; } else if max < 1000 { size = max - over; }
                let f = fs::File::create(&path).unwrap();
                f.set_len(size).unwrap();
                f.set_permissions(fs::Permissions::from_mode(0o600 | mode)).unwrap();
            }
        }
        if what > 5 && over == 0 && kind.maximum() > 1000 { return Ok(()); }
        let read = read_private(&path, kind);
        match what {
            0 => prop_assert!(read.unwrap().is_none()),
            1..=3 => prop_assert!(read.is_err()),
            _ => {
                prop_assert_eq!(read.is_ok(), size <= kind.maximum() as u64);
                if let Ok(bytes) = read { prop_assert_eq!(bytes.unwrap().len() as u64, size); }
                prop_assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
            }
        }
    }
}

/// A pairing of this Host by words, as its journal and the histories tell it.
struct Pairing {
    journal: StandaloneJournal,
    before: Vec<SignedRoster>,
    accepted: SignedRoster,
    desk: DeviceKeys,
}

fn pairing(own: &DeviceKeys) -> Pairing {
    let desk = new();
    let first = testing::computer(URL, 1000, &desk, &new());
    let device: testing::Device<'_> = &[("host", Role::Daemon, own)];
    let proposal = testing::enroll_draft(&first, desk.sign_key(), 1001, device);
    let operation = proposal.membership.enrollments.last().unwrap().id.clone();
    let accepted = testing::consented(proposal.clone(), &[own])
        .sign(&desk)
        .unwrap();
    let tokens = |v: &[&SignedRoster]| v.iter().map(|r| r.token().to_string()).collect();
    let journal = StandaloneJournal {
        intent: AdoptionIntent {
            operation: operation.clone(),
            expires_at: 1601,
            target: JoinTarget::StandaloneDaemon {
                daemon: PublicIdentity {
                    name: "host".into(),
                    sign_key: own.sign_key(),
                    noise_key: own.noise_key(),
                },
            },
        },
        proposal: CompanionProposal {
            operation,
            predecessor: tokens(&[&first]),
            proposal,
            transcript: ConsentTranscript::Pairing {
                final_noise_hash: b64::encode(&[42; 32]),
            },
        },
        consent_may_have_left: true,
        accepted: tokens(&[&first, &accepted]),
        installed: true,
    };
    Pairing {
        journal,
        before: vec![first],
        accepted,
        desk,
    }
}

fn write_journal(store: &Store, j: &StandaloneJournal) {
    let bytes = serde_json::to_vec(j).unwrap();
    write_private(&store.dir.join("standalone-adoption.json"), &bytes).unwrap();
}

proptest! {
    #![proptest_config(few(48))]
    /// Bug: the pair command said "already in your Ring" while the earlier attempt was not
    /// finished, or when its receipt did not fit the stored Ring. And a computer could start a
    /// second membership while its consent to the first one was still out.
    #[test]
    fn a_pairing_counts_only_with_its_receipt_and_the_stored_ring(
        journal in prop::sample::select(vec!["none", "damaged", "open", "done", "done", "later", "later"]),
        roster in prop::sample::select(vec![
            "none", "before", "accepted", "more", "removed", "other",
        ]),
    ) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("ring"));
        store.ensure_dir().unwrap();
        let own = store.load_or_create_keys().unwrap();
        let p = pairing(&own);
        // A receipt may hold a version after the one that let this Host in.
        let later = testing::enroll_other(&p.accepted, &p.desk, 1002);
        match journal {
            "none" => {}
            "damaged" => write_private(&store.dir.join("standalone-adoption.json"), b"{").unwrap(),
            "open" => write_journal(&store, &StandaloneJournal {
                accepted: vec![], installed: false, ..p.journal.clone()
            }),
            "later" => write_journal(&store, &StandaloneJournal {
                accepted: [&p.before[0], &p.accepted, &later].map(|r| r.token().to_string()).into(),
                ..p.journal.clone()
            }),
            _ => write_journal(&store, &p.journal),
        }
        let next = match roster {
            "accepted" => vec![p.accepted.clone()],
            "more" => vec![p.accepted.clone(), later.clone()],
            "removed" => vec![
                p.accepted.clone(), testing::remove(&p.accepted, &p.desk, 1002, &own.sign_key()),
            ],
            "other" => vec![testing::enroll_other(&p.before[0], &p.desk, 1001)],
            _ => vec![],
        };
        if roster != "none" {
            store.write_chain(&chain(&[p.before.clone(), next].concat())).unwrap();
        }
        let want = match journal {
            "none" => EarlierPairing::Absent,
            "open" => EarlierPairing::Unresolved { expires_at: 1601 },
            "done" if roster == "accepted" || roster == "more" => EarlierPairing::Installed,
            "later" if roster == "more" => EarlierPairing::Installed,
            _ => EarlierPairing::Other,
        };
        prop_assert_eq!(earlier_pairing(&store), want);
        let free = matches!(want, EarlierPairing::Absent | EarlierPairing::Installed);
        prop_assert_eq!(refuse_unresolved_standalone(&store).is_ok(), free);
        // A removed computer can leave, unless its consent may still be answered.
        let idle = idle_for_set_aside(&store, &own);
        prop_assert_eq!(idle.is_ok(), ["none", "done", "later"].contains(&journal));
    }

    /// Bug: after a pair command was cut off, its attempt was looked at only when the words had
    /// expired; or it was given up although the approval could still come; or the Daemon worked
    /// on it together with the command.
    #[test]
    fn an_unfinished_pairing_is_taken_up_at_once_and_given_up_only_when_it_is_over(
        journal in prop::sample::select(vec!["none", "done", "open", "open", "open", "open"]),
        expired: bool, command_runs in prop::bool::weighted(0.3), answer in 0usize..8,
    ) {
        let b = bench();
        let store = Store::new(b.d.cfg.paths.ring_dir.clone());
        store.ensure_dir().unwrap();
        let own = store.load_or_create_keys().unwrap();
        let mut j = pairing(&own).journal;
        if journal == "open" {
            let now = super::super::registry::now_ms() / 1000;
            j.intent.expires_at = if expired { now - 5 } else { now + 300 };
            j.accepted = vec![];
            j.installed = false;
        }
        if journal != "none" { write_journal(&store, &j); }
        let command = command_runs.then(|| store.offer_lock_for_test().unwrap());
        let asked = Cell::new(0);
        let status = |state| Ok(StandaloneRecoveryStatus {
            operation: j.intent.operation.clone(), expires_at: j.intent.expires_at, state,
        });
        let codes = ["not_member", "no_roster", "bad_signature", "removed", "timeout"];
        let done = maintain_standalone_with(&Standalone { d: &b.d }, || {
            asked.set(asked.get() + 1);
            // No new command can start now.
            assert!(store.try_offer_lock().unwrap().is_none());
            match answer {
                0 => status(S::Installed),
                1 => status(S::Terminal),
                2 => status(S::ReconciliationRequired),
                n => Err(format!("reconciliation_required: {}", codes[n - 3])),
            }
        });
        drop(command);
        let there = store.dir.join("standalone-adoption.json").exists();
        if journal != "open" {
            prop_assert_eq!((done, asked.get(), there), (Ok(true), 0, journal == "done"));
            return Ok(());
        }
        if command_runs && !expired {
            prop_assert_eq!((done, asked.get(), there), (Err(STANDALONE_PENDING.into()), 0, true));
            return Ok(());
        }
        prop_assert_eq!(asked.get(), 1);
        let over = answer == 1 || expired && (3..7).contains(&answer);
        prop_assert_eq!(there, !over);
        let want = match answer {
            0 => Ok(true),
            2 => Ok(false),
            _ if over => Ok(true),
            3 | 4 => Err(STANDALONE_NOT_YET.into()),
            n => Err(format!("reconciliation_required: {}", codes[n - 3])),
        };
        prop_assert_eq!(done, want);
    }
}
