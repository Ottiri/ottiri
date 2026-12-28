//! Properties of Artifact links that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

fn info(id: u128) -> ArtifactInfo {
    ArtifactInfo {
        id: Uuid::from_u128(id),
        title: "page".into(),
        version: 1,
        changed_at_ms: 0,
        bytes: 1,
        unseen: false,
    }
}

proptest! {
    /// Bug: an agent wrote the link of its page a little wrong, or in the form of an earlier
    /// version, and a click on it opened nothing. Every form is found where it stands in the text,
    /// with nothing around it, and opens the page. A name that only ends like ours is not a link.
    #[test]
    fn a_link_opens_its_page_in_every_form(
        id in any::<u128>(),
        form in 0usize..7,
        before in prop::sample::select(vec!["", "See ", "(", "\n", "„", "[page](", "**"]),
        after in prop::sample::select(vec!["", " now", ")", ".", "/", "\n", "“", "**"]),
        foreign in prop::sample::select(vec!["", "not", "a.", "x/", "me@", "-"]),
    ) {
        let forms = [
            "https://ottiri.com/artifact/",
            "http://ottiri.com/artifact/",
            "ottiri.com/artifact/",
            "ottiri://artifact/",
            "https://ottiri.artifact/",
            "https://ottiri://artifact/",
            "ottiri.artifact/",
        ];
        let id = Uuid::from_u128(id);
        let link = format!("{}{id}", forms[form]);
        let text = format!("{before}{link}{after}");
        let at = before.len()..before.len() + link.len();
        prop_assert_eq!(links_in(&text), vec![(at, id)], "{}", text);
        prop_assert_eq!(parse_link(&link), Some(id));
        prop_assert_eq!(parse_link(&format!("{link}/")), Some(id));
        if !foreign.is_empty() {
            let name = format!("{foreign}ottiri.com/artifact/{id}");
            prop_assert_eq!(links_in(&name), vec![], "{}", name);
        }
    }

    /// Bug: a small model wrote another address around the right id, and the click went to a web
    /// site that did not exist. An address with the id of one of the session's pages opens that
    /// page, and any other address is left alone.
    #[test]
    fn an_address_with_the_id_of_a_page_means_that_page(
        ids in prop::collection::vec(any::<u128>(), 1..5),
        at in 0usize..5,
        address in "https://[a-z]{1,12}\\.[a-z]{2,3}/([a-z]{1,8}/){0,3}",
        ending in prop::sample::select(vec!["", "/", ".html", "?v=2"]),
    ) {
        let list: Vec<_> = ids.iter().map(|id| info(*id)).collect();
        let id = list[at % list.len()].id;
        prop_assert_eq!(meant(&format!("{address}{id}{ending}"), &list), Some(id));
        prop_assert_eq!(meant(&format!("{address}{ending}"), &list), None);
    }
}
