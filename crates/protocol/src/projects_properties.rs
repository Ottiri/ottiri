//! Properties of the list of Projects: many devices change it, and each Host is told in its own
//! order.

use super::*;
use proptest::prelude::*;

const NOW: u64 = 1_000;
const IDS: [&str; 5] = ["git:h/a", "git:h/b", "path:/w", "one", "two"];

#[derive(Debug, Clone)]
enum Do {
    Rename(usize, String),
    Join(usize, usize),
    Separate(usize),
    Delete(usize),
    Talk(usize, bool),
    Manager(usize, Option<String>),
    Answers(usize, bool),
}

fn change() -> impl Strategy<Value = Do> {
    let id = 0..IDS.len();
    prop_oneof![
        1 => (id.clone(), "[a-c]{1,3}").prop_map(|(id, name)| Do::Rename(id, name)),
        3 => (id.clone(), id.clone()).prop_map(|(id, into)| Do::Join(id, into)),
        1 => id.clone().prop_map(Do::Separate),
        1 => id.clone().prop_map(Do::Delete),
        2 => (id.clone(), any::<bool>()).prop_map(|(id, on)| Do::Talk(id, on)),
        2 => (id.clone(), prop::option::of("[a-b]")).prop_map(|(id, who)| Do::Manager(id, who)),
        1 => (id, any::<bool>()).prop_map(|(id, on)| Do::Answers(id, on)),
    ]
}

fn apply(list: &mut Projects, what: &Do, now: u64) {
    _ = match what {
        Do::Rename(id, name) => list.rename(IDS[*id], name, now),
        Do::Join(id, into) => list.join(IDS[*id], IDS[*into], now),
        Do::Separate(id) => list.separate(IDS[*id], now),
        Do::Delete(id) => list.delete(IDS[*id], now),
        Do::Talk(id, on) => list.set_talk(IDS[*id], *on, now),
        Do::Manager(id, who) => {
            let who = who.clone().map(|key| Manager { host: None, key });
            list.set_manager(IDS[*id], who, now)
        }
        Do::Answers(id, on) => list.set_answers(IDS[*id], *on, now),
    };
}

/// Let a device talk to Hosts until none needs anything. A Host answers as `projects.rs` in
/// `ottirid` does.
/// `old`: the one that does not know the switch for communication and drops it.
fn settle(device: &mut Carrier, hosts: &mut [Projects], reach: &[bool], old: Option<usize>) {
    for _ in 0..20 {
        let mut quiet = true;
        for (at, host) in hosts.iter_mut().enumerate().filter(|(at, _)| reach[*at]) {
            let (name, digest) = (at.to_string(), host.digest());
            let Some(step) = device.next(&name, None, Some(&digest), NOW) else {
                continue;
            };
            quiet = false;
            if let Step::Merge(list, _) = step {
                host.merge(&list, NOW);
                if old == Some(at) {
                    *host = std::mem::take(host).silent();
                }
            }
            let held = Held {
                digest: host.digest(),
                list: host.clone(),
                ..Default::default()
            };
            device.got(&name, false, held, NOW);
        }
        if quiet {
            return;
        }
    }
    panic!("the devices never stop talking");
}

proptest! {
    /// Whoever changes what, with which clock, and whichever Hosts were off at that time: once a
    /// device has reached all of them, all say the same, and so does every other device.
    #[test]
    fn every_host_ends_with_the_same_list(
        steps in prop::collection::vec(
            (0usize..2, change(), 0u64..5, prop::collection::vec(any::<bool>(), 3)), 1..25),
        old in prop::option::of(0usize..3),
    ) {
        let mut devices = [Carrier::default(), Carrier::default()];
        let mut hosts = vec![Projects::default(); 3];
        for (who, what, now, reach) in &steps {
            devices[*who].change(|list| apply(list, what, *now));
            settle(&mut devices[*who], &mut hosts, reach, old);
        }
        for device in [0, 1, 0] {
            settle(&mut devices[device], &mut hosts, &[true; 3], old);
        }
        // An older Host never takes the switch from the others.
        let whole = devices[0].shown();
        for (at, host) in hosts.iter().enumerate() {
            let same = if old == Some(at) { whole.clone().silent() } else { whole.clone() };
            prop_assert_eq!(host, &same);
        }
        prop_assert_eq!(&devices[1].shown(), &whole);
        // Every id ends somewhere, and all parts of one Project say the same.
        for id in IDS {
            let end = hosts[0].end(id);
            prop_assert_eq!(hosts[0].end(end), end);
        }
    }

    /// A change that a person sees done wins over everything it replaced, also with a clock that is
    /// up to a day behind.
    #[test]
    fn the_last_change_is_the_one_that_counts(
        steps in prop::collection::vec((change(), 0..AHEAD_MAX_MS - 100), 0..12), id in 0..IDS.len(),
    ) {
        let mut list = Projects::default();
        steps.iter().for_each(|(what, now)| apply(&mut list, what, *now));
        let before = list.clone();
        list.delete(IDS[id], 0).unwrap();
        let mut late = list.clone();
        late.merge(&before, AHEAD_MAX_MS);
        prop_assert_eq!(&late, &list);
        prop_assert_eq!(late.there(IDS[id]), None);
        prop_assert!(!late.talks(IDS[id]));
        // Turned off is off, whatever an older copy says.
        let mut off = before.clone();
        off.restore(IDS[id], 0).unwrap();
        off.set_talk(IDS[id], false, 0).unwrap();
        off.merge(&before, AHEAD_MAX_MS);
        prop_assert!(!off.talks(IDS[id]));
    }
}

#[test]
fn a_remote_is_the_same_however_it_is_written() {
    let id = |url| Place::new("/r", "/r", Some(url)).id;
    for url in [
        "git@github.com:Some/Thing.git",
        "https://github.com/some/thing",
        "https://user:secret@github.com/Some/Thing.git/",
        "ssh://git@github.com:22/Some/Thing.git",
        "git://GitHub.com/some/thing.git",
    ] {
        assert_eq!(id(url), "git:github.com/some/thing", "{url}");
    }
    assert_eq!(id("git@host.example:Team/App"), "git:host.example/Team/App");
    // None of these may show a password.
    for odd in [
        "https://me:ab/cd@h.x/a/r.git",
        "me:tok@h.x:a/r.git",
        "ext::curl -H token:S x",
    ] {
        assert_eq!(id(odd), "path:/r", "{odd}");
    }
    for folder in ["/srv/a.git", "../a", "C:\\a", "C:/a", "file:///srv/a.git"] {
        assert_eq!(id(folder), "path:/r", "{folder}");
    }
}

#[test]
fn the_folder_suggests_and_the_choice_decides() {
    let place = |id: &str, root: &str| Place {
        id: id.into(),
        root: root.into(),
        name: String::new(),
    };
    let app = place("git:h/app", "/work/app");
    let mut list = Projects::default();
    let none = Map::new();
    // Nothing is known outside a repository.
    assert_eq!(list.of(&none, "/work", None), None);
    assert_eq!(
        list.of(&none, "/work/app/src", Some(&app)),
        Some("git:h/app")
    );
    list.create("team", "Team", 1).unwrap();
    list.join("path:/work", "team", 2).unwrap();
    // A folder counts for what is in it, but a repository in it is its own.
    assert_eq!(list.of(&none, "/work/notes", None), Some("team"));
    assert_eq!(list.of(&none, "/workshop", None), None);
    assert_eq!(list.of(&none, "/work/app", Some(&app)), Some("git:h/app"));
    list.join("path:/work/app/docs", "team", 3).unwrap();
    assert_eq!(list.of(&none, "/work/app/docs/x", Some(&app)), Some("team"));
    let choice = |id: &str| Map::from_iter([(META.to_owned(), Value::from(id))]);
    assert_eq!(list.of(&choice(""), "/work/notes", None), None);
    assert_eq!(
        list.of(&choice("git:h/app"), "/work/notes", None),
        Some("git:h/app")
    );
    // A joined Project takes all its Terminals along, and gives them back.
    list.join("git:h/app", "team", 4).unwrap();
    assert_eq!(list.of(&choice("git:h/app"), "/x", None), Some("team"));
    list.separate("git:h/app", 5).unwrap();
    assert_eq!(list.of(&none, "/work/app", Some(&app)), Some("git:h/app"));
    // Deleted: none, for those that were chosen into it and those that followed.
    list.delete("git:h/app", 6).unwrap();
    assert_eq!(list.of(&none, "/work/app", Some(&app)), None);
    assert_eq!(list.of(&choice("git:h/app"), "/x", None), None);
}

/// A list that was filled, or a clock that was wrong, on one device stops no other one.
#[test]
fn no_device_can_block_the_list() {
    let entry = |at, deleted| Entry {
        at,
        deleted,
        name: Some("x".into()),
        ..Default::default()
    };
    let far = Projects([("one".to_owned(), entry(u64::MAX / 2 - 1, true))].into());
    let mut list = Projects::default();
    list.create("one", "One", NOW).unwrap();
    assert!(!list.merge(&far, NOW));
    // On the device itself, once its clock is right.
    let mut own = Projects::restored(far);
    own.rename("one", "Again", NOW + 1).unwrap();
    assert!(list.merge(&own, NOW));
    assert_eq!(list.name("one"), "Again");

    let many = |from: usize, deleted| {
        let entries = (from..from + ENTRIES_MAX).map(|n| (n.to_string(), entry(1, deleted)));
        Projects(entries.collect())
    };
    let (gone, other) = (many(0, true), many(ENTRIES_MAX, true));
    list.merge(&gone, NOW);
    assert!(list.has("one"));
    list.create("two", "Two", NOW).unwrap();
    assert!(list.has("two") && list.0.len() == ENTRIES_MAX);
    let (mut ab, mut ba) = (gone.clone(), other.clone());
    ab.merge(&other, NOW);
    ba.merge(&gone, NOW);
    assert_eq!(ab, ba);
}

/// A Host that is not in the Ring learns nothing about other Projects than those of its
/// Terminals, and what it has does not reach the Ring.
#[test]
fn a_host_apart_gets_only_what_it_has() {
    let mut device = Carrier::default();
    device
        .change(|it| {
            it.create("mine", "Mine", 5)?;
            it.create("other", "Other", 5)
        })
        .unwrap();
    let mut host = Projects::default();
    host.create("theirs", "Theirs", 1).unwrap();
    host.join("git:h/a", "theirs", 1).unwrap();
    let held = |list: &Projects| Held {
        digest: list.digest(),
        list: list.clone(),
        ..Default::default()
    };
    let used = |ids: &[&str]| {
        ids.iter()
            .map(|it| (*it).to_owned())
            .collect::<BTreeSet<_>>()
    };
    let none = used(&[]);
    assert_eq!(device.next("ssh", Some(&none), None, NOW), Some(Step::Get));
    assert!(device.got("ssh", true, held(&host), NOW));
    assert_eq!(device.next("ssh", Some(&none), None, NOW), None);
    assert_eq!(device.shown().name("theirs"), "Theirs");
    assert!(!device.list().has("theirs"));
    // The same repository on another Host is not regrouped.
    assert_eq!(device.shown().end("git:h/a"), "git:h/a");
    // A Terminal there was put into one of mine. It knows another one from before.
    host.merge(&device.list().only(["mine", "other"]), NOW);
    device.got("ssh", true, held(&host), NOW);
    device
        .change(|it| {
            it.rename("mine", "New", 6)?;
            it.set_talk("mine", true, 7)?;
            it.rename("other", "Secret", 6)
        })
        .unwrap();
    let mine = used(&["mine", "unknown"]);
    let Some(Step::Merge(sent, _)) = device.next("ssh", Some(&mine), None, NOW) else {
        panic!("it was not told");
    };
    assert_eq!((sent.name("mine"), sent.name("other")), ("New", "Other"));
    assert!(!sent.talks("mine"), "my switch is not theirs");
    // It could not save that: it is not sent again and again.
    device.failed("ssh");
    assert_eq!(device.next("ssh", Some(&mine), None, NOW), None);
}

/// What an agent with Control can do to a Project never turns a switch on again.
#[test]
fn a_deleted_or_joined_project_comes_back_with_its_switch_off() {
    let mut list = Projects::default();
    for id in ["one", "two", "both"] {
        list.create(id, id, 1).unwrap();
        list.set_talk(id, id != "both", 2).unwrap();
    }
    list.delete("one", 3).unwrap();
    list.rename("one", "again", 4).unwrap();
    assert!(list.has("one") && !list.talks("one"));
    list.join("two", "both", 3).unwrap();
    assert!(!list.talks("two"));
    list.separate("two", 4).unwrap();
    assert!(list.has("two") && !list.talks("two"));
}
