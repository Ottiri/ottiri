//! Properties of the replay that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use proptest::sample::select;

/// What a program prints, with the switches of bracketed paste among it. Whether it is on after.
fn printed() -> impl Strategy<Value = (Vec<u8>, bool)> {
    let part = prop_oneof![
        4 => "[a-zö ]{0,30}\n?".prop_map(|s| (s.into_bytes(), None)),
        1 => "\x1b\\[[0-9]{1,2}m".prop_map(|s| (s.into_bytes(), None)),
        2 => select(vec!["\x1b[?2004h", "\x1b[?25;2004h"])
            .prop_map(|s| (s.as_bytes().to_vec(), Some(true))),
        // Off, a full reset, and a soft one.
        2 => select(vec!["\x1b[?2004l", "\x1bc", "\x1b[!p"])
            .prop_map(|s| (s.as_bytes().to_vec(), Some(false))),
    ];
    prop::collection::vec(part, 0..40).prop_map(|parts| {
        let mut on = false;
        let mut all = Vec::new();
        for (bytes, switch) in parts {
            all.extend(bytes);
            on = switch.unwrap_or(on);
        }
        (all, on)
    })
}

fn paste_mode(bytes: &[u8]) -> bool {
    let mut mode = PasteMode::default();
    vte::Parser::new().advance(&mut mode, bytes);
    mode.0
}

proptest! {
    /// Bug: the start of the output, with the switch for bracketed paste, was cut from the replay.
    /// A paste into Pi was then one message per line. A program that switched it off, also with a
    /// reset, has it off.
    #[test]
    fn a_replay_has_the_paste_mode_of_the_program(
        (output, on) in printed(),
        cap in 1usize..200,
        max in 0usize..200,
        piece in 1usize..50,
    ) {
        let mut r = ReplayBuffer::new(cap);
        for bytes in output.chunks(piece) {
            r.push(bytes);
        }
        prop_assert_eq!(r.bracketed_paste(), on);
        for snap in [r.snapshot(), r.snapshot_tail(max)] {
            prop_assert!(snap.starts_with(RESET));
            prop_assert_eq!(paste_mode(&snap), on, "{:?}", String::from_utf8_lossy(&snap));
            // Live output completes the last character: nothing is put after it.
            let head = RESET.len() + if on { BRACKETED_PASTE_ENABLE.len() } else { 0 };
            prop_assert!(output.ends_with(&snap[head..]));
            prop_assert!(snap.len() <= head + cap);
        }
    }
}
