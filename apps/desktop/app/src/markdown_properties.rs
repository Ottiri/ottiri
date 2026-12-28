//! Properties of the Markdown of an agent that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

/// The lines that a block shows, as Slint holds them.
fn lines(text: &StyledText) -> Vec<String> {
    let whole = format!("{text:?}");
    let parts = whole.split("text: \"").skip(1);
    parts
        .map(|part| part.split("\", formatting").next().unwrap())
        .map(|part| part.replace("\\u{a0}", "\u{a0}"))
        .collect()
}

fn said(blocks: &[Block]) -> String {
    let all = blocks.iter().flat_map(|block| lines(&block.text));
    all.collect::<Vec<_>>().join("\n")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(5))]

    /// Bug: a message of marks around nothing was not shown at all.
    #[test]
    fn a_message_always_shows_something(text in "[>#*_`~|\\[\\]() \n-]{0,4}[>#*_`~|\\[\\]()-][>#*_`~|\\[\\]() \n-]{0,8}") {
        prop_assert!(!read(&text, 76).is_empty());
    }

    /// Bug: marks in one part of a message, such as a long rule or quotes in code, turned all of
    /// it into plain text.
    #[test]
    fn marks_do_not_undo_the_others(
        mark in prop::sample::select(vec!["> ", "- ", "* ", "+ ", "1. "]),
        times in 1usize..80,
        word in "[a-z]{1,8}",
    ) {
        let code = mark.repeat(times);
        let blocks = read(&format!("**{word}**\n\n```\n{code}x\n```\n\n{}\n\n**{word}**", "- ".repeat(times.max(3))), 76);
        let bold = StyledText::from_markdown(&format!("**{word}**")).unwrap();
        prop_assert_eq!(&blocks[0].text, &bold);
        prop_assert_eq!(&blocks.last().unwrap().text, &bold);
        prop_assert_eq!(blocks[1].kind, Kind::Code);
        let line = format!("{code}x");
        prop_assert_eq!(blocks[1].source.as_deref(), Some(line.as_str()));
    }

    /// Bug: text with a sign that the window itself uses in its texts, or with characters that
    /// mean something in Markdown, lost all its marks or read differently.
    #[test]
    fn text_reads_as_it_was_written(text in "[a-z]([a-z0-9 *_`\\[\\]<>#&!{}\\\\|~$()+.:=-]|\u{e541}|界){0,30}[a-z]") {
        let mut line = Inline::default();
        line.text(&text);
        let shown = StyledText::from_markdown(&line.marked);
        prop_assert!(shown.is_ok(), "{}", line.marked);
        let expected = text.replace(PLACE, "");
        prop_assert_eq!(shown.unwrap(), StyledText::from_plain_text(&expected));
    }

    /// Bug: a link said one place and led to another. The user could not see where a click goes.
    #[test]
    fn a_link_shows_the_computer_it_leads_to(
        label in "[a-z]{1,10}( [a-z]{1,6})?|https://good\\.example/[a-z]{0,5}|good\\.example",
        user in "([a-z.]{1,12}@)?",
        host in "[a-z]{1,9}\\.(test|example)",
        path in "(/[a-z]{0,6}){0,2}",
    ) {
        let blocks = read(&format!("[{label}](https://{user}{host}{path})"), 76);
        let text = said(&blocks);
        // It does not say so when nothing can be opened, or the label is the address.
        prop_assert!(text.contains(&host), "{text}");
        if label != host && label != format!("https://{host}{path}") {
            let named = text.ends_with(&format!("({host})"));
            let refused = text.ends_with(&format!("({}{user}{host}{path})", "https://"));
            prop_assert!(named || refused, "{text}");
        }
    }

    /// Bug: a table that was a little too wide for the window fell apart into lists, and long
    /// cells were cut off.
    #[test]
    fn a_table_stays_a_table_in_a_narrow_window(
        rows in prop::collection::vec(prop::collection::vec("[a-z]{1,8}( [a-z]{1,8}){0,9}", 3), 2..6),
        columns in 40usize..120,
    ) {
        let line = |row: &Vec<String>| format!("|{}|\n", row.join("|"));
        let text = format!("{}|-|-|-|\n{}", line(&rows[0]), rows[1..].iter().map(line).collect::<String>());
        let blocks = read(&text, columns);
        prop_assert!(blocks.iter().all(|block| block.kind == Kind::Code));
        let shown = said(&blocks);
        for line in shown.lines() {
            prop_assert!(line.chars().count() <= columns, "{line:?} {columns}");
        }
        for word in rows.iter().flatten().flat_map(|cell| cell.split(' ')) {
            prop_assert!(shown.contains(word), "{word} is missing in {shown}");
        }
        // It is copied as it was, not as it fits here.
        let source = blocks[0].source.as_deref().unwrap();
        for cell in rows.iter().flatten() {
            prop_assert!(source.contains(&format!("| {cell} |")), "{source}");
        }
    }
}

proptest! {
    // One slow case says enough: smaller ones would take minutes to try.
    #![proptest_config(ProptestConfig { max_shrink_iters: 0, ..ProptestConfig::with_cases(5) })]

    /// Bug: a message with many quotes in each other kept the window busy for seconds: the end of
    /// each one counted all that were open. So did a table that said a long name in every row.
    #[test]
    fn no_message_keeps_the_window_busy(
        mark in prop::sample::select(vec!["> ", "> - ", "- ", "1. ", "[", "![", "*a_", "`a``", "| ", "<a ", "[](x)"]),
        name in 2048usize..4096,
        // With many columns it does not fit any more.
        columns in 8usize..40,
    ) {
        const SIZE: usize = 24 * 1024;
        let head = format!("|{}", "n".repeat(name)).repeat(columns);
        let rows = format!("{}|\n", "|x".repeat(columns)).repeat(SIZE / (2 * columns));
        let table = format!("{head}|\n{}|\n{rows}", "|-".repeat(columns));
        let quotes = ">".repeat(SIZE) + "a";
        for text in [quotes, mark.repeat(SIZE / mark.len()) + "a", table] {
            // The best of three: a busy computer is not a slow message.
            let mut best = std::time::Duration::MAX;
            for _ in 0..3 {
                let start = std::time::Instant::now();
                prop_assert!(!read(&text, 76).is_empty());
                best = best.min(start.elapsed());
                if best.as_millis() < 900 {
                    break;
                }
            }
            prop_assert!(best.as_millis() < 900, "{best:?}");
        }
    }
}
