//! Properties of the log.

use super::*;
use proptest::prelude::*;

/// A part of a URL that must not be logged. Capitals occur nowhere else in the test.
fn secret() -> impl Strategy<Value = Option<String>> {
    proptest::option::of("[A-Z]{4,12}([:=&%.][A-Z]{1,8}){0,2}")
}

proptest! {
    /// No bug that was released, but a rule of the log since its first day: it never shows what a
    /// URL carries, such as a password, a signed download link or the answer to a login. Of every
    /// URL only the place is logged, whatever stands around it, and a message of several lines
    /// stays one entry.
    #[test]
    fn a_log_line_shows_the_place_of_a_url_and_nothing_it_carries(
        parts in proptest::collection::vec((
            "[a-z@?#:/ \n]{0,8}[ \n\"'<(]", "https?|ssh|wss", secret(), "[a-z]{1,8}(\\.[a-z]{2,3})?(:[0-9]{2,4})?",
            "(/[a-z0-9@._-]{0,6}){0,3}", secret(), secret(), "[ \n\"'>)]",
        ), 1..5),
    ) {
        let (mut message, mut places) = (String::new(), Vec::new());
        for (before, scheme, user, host, path, query, fragment, after) in &parts {
            let user = user.as_ref().map_or(String::new(), |u| format!("{u}@"));
            let query = query.as_ref().map_or(String::new(), |q| format!("?{q}"));
            let fragment = fragment.as_ref().map_or(String::new(), |f| format!("#{f}"));
            message += &format!("{before}{scheme}://{user}{host}{path}{query}{fragment}{after}");
            places.push(format!("{scheme}://{host}{path}"));
        }
        let logged = line("INFO", format_args!("{message}"));
        let (_, shown) = logged.split_once(" INFO ").unwrap();
        prop_assert!(!shown.contains(|c: char| c.is_ascii_uppercase()), "{shown}");
        prop_assert_eq!(logged.matches('\n').count(), 1);
        let mut rest = shown;
        for place in places {
            let at = rest.find(&place);
            prop_assert!(at.is_some(), "{place} is not in {rest}");
            rest = &rest[at.unwrap() + place.len()..];
        }
    }
}
