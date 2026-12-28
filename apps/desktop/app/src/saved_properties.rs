//! Properties of the files of a profile's windows that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::path::PathBuf;

struct Root(PathBuf);

impl Root {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("ottiri-saved-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join(FOLDER)).unwrap();
        Self(root)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

proptest! {
    // Each case writes real files.
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Bug: the Host of a profile did not start any more after an SSH Host had been added: the
    /// list was in the profile's root, which may hold nothing else. And a second window put
    /// back the list that it had read at its start.
    #[test]
    fn the_host_list_belongs_to_all_windows_and_not_to_the_root(
        steps in prop::collection::vec((any::<bool>(), 0usize..6, any::<bool>()), 1..8),
    ) {
        let root = Root::new();
        let mut expected: Vec<String> = Vec::new();
        for (adds, n, looks) in steps {
            let target = format!("me@host{n}");
            let known = expected.contains(&target);
            let saved = match adds {
                true => change(&root.0, |hosts| hosts.push(Saved::new("", &target))),
                false => change(&root.0, |hosts| hosts.retain(|host| host.ssh_target != target)),
            };
            prop_assert_eq!(saved.is_ok(), !(adds && known));
            if !adds {
                expected.retain(|other| *other != target);
            } else if !known {
                expected.push(target);
            }
            if looks {
                Look::default().save(&root.0).unwrap();
            }
            let now: Vec<_> = load(&root.0).unwrap().into_iter().map(|host| host.ssh_target).collect();
            prop_assert_eq!(&now, &expected);
            let inside = fs::read_dir(&root.0).unwrap().map(|it| it.unwrap().file_name());
            prop_assert_eq!(inside.collect::<Vec<_>>(), ["xdg"]);
        }
    }
}
