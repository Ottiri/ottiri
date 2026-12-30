//! Properties of the way to a Host that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

// On Windows the shell that runs this belongs to the SSH server.
#[cfg(unix)]
proptest! {
    // Each case starts a shell.
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// Bug: an SSH Host was not found where the installer had put it: a login without a terminal
    /// does not have that folder in its PATH.
    #[test]
    fn a_host_is_found_where_the_installer_puts_it(name in "[a-z][a-z '\"$;]{0,8}[a-z]", elsewhere in any::<bool>()) {
        let root = std::env::temp_dir().join(format!("ottiri-connect-{}", Uuid::new_v4()));
        let (home, other) = (root.join(name), root.join("bin"));
        let mut places = vec![(home.join(".local/bin"), "home")];
        places.extend(elsewhere.then(|| (other.clone(), "path")));
        for (place, said) in places {
            fs::create_dir_all(&place).unwrap();
            let program = place.join("ottirid");
            fs::write(&program, format!("#!/bin/sh\necho {said} \"$@\"\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let ran = Command::new("/bin/sh")
            .args(["-c", CONNECT])
            .env_clear()
            .env("HOME", &home)
            .env("PATH", format!("{}:/usr/bin:/bin", other.display()))
            .output();
        fs::remove_dir_all(&root).unwrap();
        // One that the person put into the PATH comes first.
        let first = if elsewhere { "path" } else { "home" };
        let said = String::from_utf8(ran.unwrap().stdout).unwrap();
        prop_assert_eq!(said, format!("{first} connect\n"));
    }
}

proptest! {
    /// Bug: the sessions changed their places after a restart of the window or the Host, and a
    /// new one appeared anywhere between them.
    #[test]
    fn sessions_keep_their_places(started in prop::collection::vec(0u64..5, 1..8), shuffled in any::<prop::sample::Index>()) {
        let session = |(n, at): (usize, &u64)| -> TerminalInfo {
            // The ids say nothing about the order.
            let id = Uuid::from_u128((n as u128 * 7919) % 101);
            let spec = serde_json::json!({"cwd": "/"});
            serde_json::from_value(serde_json::json!({"terminal": id, "createdAtMs": at, "spec": spec, "meta": {}})).unwrap()
        };
        let ids = |list: &[TerminalInfo]| list.iter().map(|info| info.terminal).collect::<Vec<_>>();
        let mut list: Vec<_> = started.iter().enumerate().map(session).collect();
        let mut again = list.clone();
        again.rotate_left(shuffled.index(started.len()));
        again.reverse();
        in_order(&mut list);
        in_order(&mut again);
        prop_assert_eq!(ids(&list), ids(&again));
        // A new one comes last, and the others stay.
        let new = TerminalInfo { terminal: Uuid::nil(), created_at_ms: 9, ..list[0].clone() };
        again.insert(0, new);
        in_order(&mut again);
        prop_assert_eq!(ids(&again[..list.len()]), ids(&list));
    }
}
