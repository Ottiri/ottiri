//! Properties of a project's changes that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

fn files() -> impl Strategy<Value = Vec<GitFile>> {
    let column = prop::sample::select(vec![" ", "M", "A", "D", "R"]);
    let file = (0usize..9, column.clone(), column, "[a-z]{1,3}/?");
    prop::collection::vec(file, 1..6).prop_map(|files| {
        let file = |(at, (n, staged, unstaged, name)): (usize, (usize, &str, &str, String))| {
            let new = n == 0;
            GitFile {
                path: format!("{at}/{name}"),
                orig_path: None,
                staged: if new { "?" } else { staged }.into(),
                unstaged: if new { "?" } else { unstaged }.into(),
            }
        };
        files.into_iter().enumerate().map(file).collect()
    })
}

proptest! {
    /// Bug: a file that was staged and then changed again was one row for two things: a click
    /// marked both, and showed the changes of the other one.
    #[test]
    fn each_row_is_one_state_of_one_file(files in files()) {
        let status = Status { is_repo: true, branch: "main".into(), ahead: 0, behind: 0, files };
        let rows = changes(&status);
        for (at, row) in rows.iter().enumerate() {
            let same: Vec<_> = (0..rows.len()).filter(|other| rows[*other].same(row)).collect();
            prop_assert_eq!(same, [at]);
        }
        for file in &status.files {
            let modes: Vec<_> = rows.iter().filter(|row| row.path == file.path).map(|row| row.mode).collect();
            let wanted: Vec<_> = match (file.staged.as_str(), file.unstaged.as_str()) {
                ("?", _) => vec![Mode::Untracked],
                ("A", "A") | ("D", "D") => vec![Mode::Unstaged],
                (staged, unstaged) => {
                    let one = (unstaged != " ").then_some(Mode::Unstaged);
                    one.into_iter().chain((staged != " ").then_some(Mode::Staged)).collect()
                }
            };
            prop_assert_eq!(modes, wanted);
        }
    }

    /// Bug: a new folder was a row without a name.
    #[test]
    fn every_row_has_a_name(path in "([a-z .]{1,5}/){0,3}[a-z .]{1,5}/{0,2}") {
        let (folder, name) = ottiri_terminal::place::split(&path);
        prop_assert!(!name.is_empty() && !name.contains('/'));
        prop_assert!(path.starts_with(folder) && path.contains(name));
    }
}
