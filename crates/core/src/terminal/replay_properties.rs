//! Properties of the replay that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use proptest::sample::select;

/// What a program prints, with the switches of bracketed paste among it. Whether it is on after.
fn printed() -> impl Strategy<Value = (Vec<u8>, bool)> {
    let part = prop_oneof![
        4 => "[a-zö\\x00 ]{0,30}\n?".prop_map(|s| (s.into_bytes(), None)),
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

/// What a replay shows of `output` with room for `cap` bytes, of which at most `max` count: all of
/// it, or whole lines from the first that begins in there, or else from the first escape sequence.
fn whole_lines(output: &[u8], cap: usize, max: usize) -> &[u8] {
    let window = &output[output.len().saturating_sub(cap.min(max))..];
    if window.len() == output.len() {
        return output;
    }
    let line = window.iter().position(|b| *b == b'\n').map(|i| i + 1);
    let start = line.or_else(|| window.iter().position(|b| *b == 0x1b));
    &window[start.unwrap_or(window.len())..]
}

fn paste_mode(bytes: &[u8]) -> bool {
    let mut mode = PasteMode::default();
    vte::Parser::new().advance(&mut mode, bytes);
    mode.0
}

proptest! {
    /// Bug: the start of the output, with the switch for bracketed paste, was cut from the replay.
    /// A paste into Pi was then one message per line. A program that switched it off, also with a
    /// reset, has it off. The replay begins with a whole line and has all of the output while there
    /// is room for it. Nothing is put after it: live output completes its last character.
    #[test]
    fn a_replay_is_the_end_of_the_output_with_the_paste_mode_of_the_program(
        (output, on) in printed(),
        cap in 1usize..200,
        exact in 0usize..4,
        max in 0usize..200,
        piece in prop_oneof![1usize..50, Just(usize::MAX)],
    ) {
        // Often the output fills the room to the byte, or is one more.
        let cap = if exact < 2 { output.len().saturating_sub(exact).max(1) } else { cap };
        let mut r = ReplayBuffer::new(cap);
        for bytes in output.chunks(piece) {
            r.push(bytes);
            prop_assert!(r.len() <= cap);
        }
        prop_assert_eq!(r.bracketed_paste(), on);
        for (snap, max) in [(r.snapshot(), usize::MAX), (r.snapshot_tail(max), max)] {
            let enable = if on { BRACKETED_PASTE_ENABLE } else { b"" };
            let want = [RESET, enable, whole_lines(&output, cap, max)].concat();
            prop_assert_eq!(&snap, &want, "{:?}", String::from_utf8_lossy(&snap));
            prop_assert_eq!(paste_mode(&snap), on, "{:?}", String::from_utf8_lossy(&snap));
        }
    }
}
