//! Properties of the list by Project, over what Hosts can report.

use super::*;
use ottiri_hostlink::HostStatus;
use proptest::prelude::*;
use serde_json::json;

/// The sessions of a Host: the repository each is in, if any, and what was chosen for it.
type Sessions = Vec<(Option<usize>, Option<usize>)>;

const CHOSEN: [&str; 4] = ["", "one", "two", "gone"];

fn list() -> Projects {
    let mut list = Projects::default();
    list.create("one", "Website", 1).unwrap();
    list.create("two", "ape", 1).unwrap();
    list.create("gone", "Gone", 1).unwrap();
    list.delete("gone", 2).unwrap();
    list
}

/// Each Host has the repositories somewhere else. An older one says nothing about them.
fn host(at: usize, sessions: &Sessions, knows: bool) -> HostSnapshot {
    let session = |(repo, chosen): &(Option<usize>, Option<usize>)| {
        let root = repo.map(|repo| format!("/h{at}/repo{repo}"));
        let cwd = root.clone().unwrap_or_else(|| "/tmp".into());
        let mut info = json!({"terminal": uuid::Uuid::new_v4(), "createdAtMs": 1, "spec": {"cwd": cwd}, "meta": {}});
        if let Some(root) = root.filter(|_| knows) {
            let id = format!("git:h/me/repo{}", repo.unwrap());
            info["place"] =
                json!({"id": id, "root": root, "name": format!("Repo{}", repo.unwrap())});
        }
        if let Some(chosen) = chosen.filter(|_| knows) {
            info["meta"]["project"] = CHOSEN[chosen].into();
        }
        serde_json::from_value(info).unwrap()
    };
    let mut status = HostStatus::initial("", "", 0);
    status.host = format!("h{at}");
    HostSnapshot {
        status,
        terminals: Some(sessions.iter().map(session).collect()),
    }
}

fn hosts() -> impl Strategy<Value = Vec<(Sessions, bool)>> {
    let session = (
        prop::option::of(0usize..3),
        prop::option::weighted(0.4, 0..CHOSEN.len()),
    );
    let host = (
        prop::collection::vec(session, 0..5),
        prop::bool::weighted(0.8),
    );
    prop::collection::vec(host, 1..4)
}

proptest! {
    /// Every session is listed once, those of one repository together whatever its path, and
    /// those without a Project last. The names are in order.
    #[test]
    fn the_list_by_project_has_each_session_once(told in hosts()) {
        let hosts: Vec<_> = told.iter().enumerate().map(|(at, (it, knows))| host(at, it, *knows)).collect();
        let knows = told.iter().enumerate().filter(|(_, it)| it.1).map(|(at, _)| format!("h{at}")).collect();
        let world = World::new((list(), Default::default()), &hosts, &knows);
        let sessions = hosts.iter().zip(&told).flat_map(|(host, (said, knows))| {
            let of = |(info, said)| (world.of(&host.status.host, info), (said, *knows));
            host.terminals.iter().flatten().zip(said).map(of).collect::<Vec<_>>()
        });
        let groups = grouped(world.all(&hosts), sessions);
        let listed: usize = groups.iter().map(|it| it.1.len()).sum();
        prop_assert_eq!(listed, told.iter().map(|it| it.0.len()).sum::<usize>());
        let named: Vec<_> = groups.iter().filter(|it| it.0 != NONE).map(|it| world.name(&it.0).to_lowercase()).collect();
        prop_assert!(named.is_sorted(), "{:?}", named);
        prop_assert!(groups.iter().rev().skip(1).all(|it| it.0 != NONE));
        for (id, sessions) in &groups {
            for ((repo, chosen), knows) in sessions {
                match (knows, chosen.map(|it| CHOSEN[it]), repo) {
                    (false, ..) => prop_assert!(id.starts_with("path:")),
                    (_, Some("" | "gone"), _) | (_, None, None) => prop_assert_eq!(id, NONE),
                    (_, Some(chosen), _) => prop_assert_eq!(id, chosen),
                    (_, None, Some(repo)) => {
                        prop_assert_eq!(id, &format!("git:h/me/repo{repo}"));
                        prop_assert_eq!(world.name(id), format!("Repo{repo}"));
                    }
                }
            }
        }
    }

    /// What a person chose is what the session has once its Host was told, whatever was changed
    /// before: also a deleted Project, a joined one and a new one.
    #[test]
    fn a_choice_is_what_the_session_gets(at in 0..CHOSEN.len() + 2, joined in any::<bool>(), deleted in any::<bool>(), resumed in any::<bool>()) {
        let mut mine = list();
        let place = Place::new("/w", "/w", Some("https://h/me/repo.git"));
        let own = place.id.clone();
        if joined {
            mine.join(&own, "one", 3).unwrap();
        }
        if deleted {
            mine.delete(&own, 4).unwrap();
        }
        let mut theirs = mine.clone();
        let suggestion = Suggestion::new(&mine, "/w", Some(&place));
        let choice = match CHOSEN.get(at) {
            Some(&"") => Choice::None,
            Some(id) => Choice::Known((*id).into()),
            None if at == CHOSEN.len() => Choice::Known(own.clone()),
            None => Choice::New("Third".into()),
        };
        let (known, value) = choice.settle(&mut mine, &suggestion, resumed, 9).unwrap();
        // The Host can belong to somebody else: it learns nothing about any other Project.
        let told: Vec<_> = known.entries().map(|(id, _)| id.to_owned()).collect();
        match &choice {
            Choice::Known(id) => prop_assert!(told.iter().all(|it| it == mine.end(id)), "{:?}", told),
            Choice::New(_) => prop_assert_eq!(told.len(), 1),
            _ => prop_assert!(told.is_empty()),
        }
        theirs.merge(&known, 9);
        let meta = value.filter(|it| !it.is_null()).map(|it| ("project".to_owned(), it));
        let meta = meta.into_iter().collect();
        let got = theirs.of(&meta, "/w", Some(&place));
        match &choice {
            Choice::None => prop_assert_eq!(got, None),
            Choice::Known(id) => prop_assert_eq!(got, Some(mine.end(id))),
            _ => prop_assert_eq!(theirs.name(got.unwrap()), "Third"),
        }
        // Written as it is shown, it is the same choice again.
        let world = World::new((mine.clone(), Default::default()), &[], &HashSet::new());
        let text = choice.text(&world, &suggestion);
        let again = Choice::typed(&text, &world, &world.all(&[]), &suggestion);
        prop_assert_eq!(again.text(&world, &suggestion), text);
    }
}
