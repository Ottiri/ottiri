//! Properties of the link to a Host that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

/// `now` moved by milliseconds.
fn moved(now: Instant, by: i64) -> Instant {
    let step = Duration::from_millis(by.unsigned_abs());
    if by < 0 {
        now.checked_sub(step).unwrap_or(now)
    } else {
        now + step
    }
}

proptest! {
    /// Bug: each read and write had its own time limit, so a Host that kept sending a little
    /// held a request, and the window with it, for as long as it liked. The end is one moment
    /// for the whole operation: after it nothing is taken, also when it is there already.
    #[test]
    fn an_operation_ends_at_one_moment(
        messages in 1usize..6,
        // Far from now on both sides, so that a slow computer changes nothing.
        by in prop_oneof![-5_000i64..=0, 20_000i64..60_000],
        writes in any::<bool>(),
    ) {
        let (mut ours, mut theirs) = ottiri_platform::local::pair().unwrap();
        let deadline = moved(Instant::now(), by);
        let bytes = encode_msg(&ServerMsg::Terminals { list: vec![] }, None).unwrap();
        for _ in 0..messages {
            theirs.write_all(&bytes).unwrap();
        }
        for _ in 0..messages {
            let end = if writes {
                send_message_before(&mut ours, &ClientMsg::TermDetach { terminal: Uuid::nil() }, Some(1), deadline, "it").err()
            } else {
                read_message_before(&mut ours, deadline, "it").err()
            };
            match end {
                None => prop_assert!(by > 0, "went on after its end"),
                Some(error) => {
                    prop_assert!(by <= 0, "{error:#}");
                    let said = format!("{error:#}");
                    prop_assert!(said.contains("it timed out"), "{}", said);
                }
            }
        }
    }
}
