//! One list over all Hosts: open sessions, past sessions and projects.
use crate::overview::Lane;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Open,
    Past,
    Project,
}

impl Group {
    pub fn heading(self) -> &'static str {
        match self {
            Self::Open => "OPEN SESSIONS",
            Self::Past => "PAST SESSIONS",
            Self::Project => "PROJECTS",
        }
    }

    /// How many are shown, without a search and with one.
    fn most(self, searching: bool) -> usize {
        match (self, searching) {
            (Self::Open, _) => 50,
            (Self::Past, true) => 40,
            (Self::Project, true) => 15,
            (_, false) => 6,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub group: Group,
    /// The same for the same thing after the list was made again.
    pub id: String,
    pub title: String,
    pub detail: String,
    /// Also searched, but not shown.
    pub more: String,
    /// The last activity in Unix milliseconds. 0 when it is not known.
    pub when: u64,
    /// Sessions that need somebody come first.
    pub lane: Option<Lane>,
}

/// How well one word fits: the start of the title, of a word in it, or anything else.
fn fit(title: &str, rest: &str, word: &str) -> Option<u8> {
    let begins = |(at, _): (usize, &str)| {
        title[..at]
            .chars()
            .next_back()
            .is_none_or(|before| !before.is_alphanumeric())
    };
    if title.starts_with(word) {
        Some(0)
    } else if title.match_indices(word).any(begins) {
        Some(1)
    } else if title.contains(word) {
        Some(2)
    } else {
        rest.contains(word).then_some(3)
    }
}

/// The entries that contain every word of `query`, best first within each group.
pub fn find<'a>(entries: &'a [Entry], query: &str) -> Vec<&'a Entry> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    let mut found: Vec<_> = entries
        .iter()
        .filter_map(|entry| {
            let title = entry.title.to_lowercase();
            let rest = format!("{}\n{}", entry.detail, entry.more).to_lowercase();
            let fits: Option<Vec<_>> = words.iter().map(|word| fit(&title, &rest, word)).collect();
            // The worst word decides: the others were easy to find.
            let score = fits?.into_iter().max().unwrap_or(0);
            let urgent = entry.lane != Some(Lane::Attention);
            Some(((entry.group, score, urgent, u64::MAX - entry.when), entry))
        })
        .collect();
    found.sort_by(|(a, x), (b, y)| a.cmp(b).then_with(|| x.title.cmp(&y.title)));
    let mut counts = [0; 3];
    found
        .into_iter()
        .map(|(_, entry)| entry)
        .filter(|entry| {
            let count = &mut counts[entry.group as usize];
            *count += 1;
            *count <= entry.group.most(!words.is_empty())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(group: Group, title: &str, detail: &str, when: u64) -> Entry {
        Entry {
            group,
            id: title.into(),
            title: title.into(),
            detail: detail.into(),
            more: "/home/me/river".into(),
            when,
            lane: None,
        }
    }

    fn titles(entries: &[Entry], query: &str) -> Vec<String> {
        let found = find(entries, query);
        found.into_iter().map(|entry| entry.title.clone()).collect()
    }

    #[test]
    fn every_word_must_fit_and_titles_count_most() {
        let entries = [
            entry(Group::Past, "Repair the ferry", "Claude · Tulip", 9),
            entry(Group::Past, "Ferry timetable", "Codex · Tulip", 1),
            entry(Group::Past, "Offerry", "Pi · laptop", 5),
            entry(Group::Open, "Shell", "ferry · Tulip", 1),
            entry(Group::Project, "river", "Tulip", 0),
        ];
        assert_eq!(
            titles(&entries, "FERRY"),
            ["Shell", "Ferry timetable", "Repair the ferry", "Offerry"]
        );
        assert_eq!(titles(&entries, "ferry codex"), ["Ferry timetable"]);
        assert_eq!(titles(&entries, "home/me tulip ferry").len(), 3);
        assert!(titles(&entries, "ferry windmill").is_empty());
        // Case can change how long a text is.
        assert!(titles(&[entry(Group::Past, "İİ ß", "", 0)], "ß").len() == 1);
    }

    #[test]
    fn without_a_search_the_latest_are_shown_and_what_needs_somebody_first() {
        let mut entries: Vec<_> = (0..20)
            .map(|n| entry(Group::Past, &format!("past {n}"), "", n))
            .collect();
        entries.push(entry(Group::Open, "new", "", 50));
        entries.push(Entry {
            lane: Some(Lane::Attention),
            ..entry(Group::Open, "waits", "", 1)
        });
        let shown = titles(&entries, " ");
        assert_eq!(shown[..3], ["waits", "new", "past 19"]);
        assert_eq!(shown.len(), 8);
        assert_eq!(titles(&entries, "past").len(), 20);
    }
}
