//! Properties of what `ottirid pair` says that fixed bugs left behind.

use super::*;
use crate::server::adoption::StandaloneCommandError as E;
use proptest::prelude::*;

fn failure(kind: usize, daemon_running: bool, cancelled: bool, minutes: Option<u64>) -> Failure {
    match kind {
        0 => Failure::Expired,
        1 => Failure::ComputerExpired,
        2 => Failure::Offline,
        3 => Failure::Cancelled,
        4 => Failure::Finishing,
        5 => Failure::Unfinished {
            daemon_running,
            cancelled,
            cause: "no answer".into(),
        },
        6 => Failure::EarlierRunning { minutes },
        7 => Failure::EarlierStopped,
        8 => Failure::AlreadyRunning,
        9 => Failure::Busy,
        10 => Failure::RateLimited,
        11 => Failure::DesktopClosed,
        _ => Failure::ComputerEarlierStopped,
    }
}

/// `line` split as a shell does, single quotes only.
fn words(line: &str) -> Vec<String> {
    let (mut out, mut word, mut quoted, mut escaped) = (vec![], String::new(), false, false);
    for c in line.chars() {
        match c {
            _ if escaped => {
                word.push(c);
                escaped = false;
            }
            '\'' => quoted = !quoted,
            '\\' if !quoted => escaped = true,
            ' ' if !quoted => out.push(std::mem::take(&mut word)),
            c => word.push(c),
        }
    }
    out.push(word);
    out
}

proptest! {
    /// Bug: after an approval, a lost connection or Ctrl-C was reported as "expired" or
    /// "cancelled", so the user started over although the computer could still join. And too many
    /// attempts were reported as a connection that fails.
    #[test]
    fn what_may_still_join_is_never_called_over(
        after_consent: bool, daemon_running: bool, cancelled: bool, limited: bool,
        cause in prop_oneof![
            Just("the code expired".to_string()), Just("cannot reach the relay".into()),
            Just("pair_running: x".into()), Just("running owner unavailable".into()), "[a-z ]{0,20}",
        ],
    ) {
        let error = match (after_consent, limited) {
            (true, _) => E::Unfinished { daemon_running, cause: cause.clone() },
            (_, true) => E::RateLimited,
            _ => E::Failed(cause.clone()),
        };
        let (code, lines) = failure_report(standalone_failure(error, cancelled));
        let first = lines[0].as_str();
        prop_assert_eq!(code == UNFINISHED_EXIT, after_consent);
        prop_assert_eq!(code == RATE_LIMITED_EXIT, limited && !after_consent);
        let over = [EXPIRED, CANCELLED, OFFLINE].contains(&first);
        prop_assert!(!(over && (after_consent || limited)));
        if after_consent {
            let want = match (cancelled, daemon_running) {
                (true, _) => UNFINISHED_CANCELLED,
                (_, true) => UNFINISHED_RUNNING,
                _ => UNFINISHED_STOPPED,
            };
            prop_assert_eq!(first, want);
        } else if !limited {
            prop_assert_eq!(first == EXPIRED, cause == "the code expired");
            prop_assert_eq!(first == CANCELLED, cancelled && cause != "the code expired");
        }
    }

    /// Bug: a message named a command that does nothing for this profile, because the profile and
    /// the Relay were missing. Each named command works when it is copied to a shell.
    #[test]
    fn a_named_command_is_whole(
        kind in 0usize..13, running: bool, cancelled: bool,
        minutes in prop::option::of(1u64..=10), profile in "/[a-z' $]{1,12}", relay in "wss://[a-z.&]{1,12}",
    ) {
        let opts = Opts {
            profile: Some(profile.clone().into()), relay: Some(relay.clone()), ..Default::default()
        };
        let (_, lines) = failure_report(failure(kind, running, cancelled, minutes));
        for line in lines {
            let full = with_commands(&line, &opts);
            prop_assert_eq!(with_commands(&line, &Opts::default()), line.clone());
            for (short, args) in [
                ("un ottirid pair", vec!["pair", "--relay", &relay]),
                ("start ottirid serve", vec!["serve"]),
            ] {
                if !line.contains(short) { continue; }
                prop_assert!(!full.contains(short));
                // A message may name both commands.
                let got = full
                    .match_indices("ottirid --profile")
                    .map(|(at, _)| words(&full[at..]))
                    .find(|got| got.get(3).is_some_and(|c| c.trim_end_matches('.') == args[0]));
                let Some(got) = got else {
                    return Err(TestCaseError::fail(format!("{} is missing: {full}", args[0])));
                };
                prop_assert_eq!(&got[1..3], &["--profile".to_string(), profile.clone()]);
                for (got, want) in got[3..].iter().zip(args) {
                    prop_assert_eq!(got.trim_end_matches('.'), want.trim_end_matches('.'));
                }
            }
        }
    }
}
