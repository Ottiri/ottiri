//! Properties of the changes panel that fixed bugs left behind.

use super::*;
use crate::testutil::{git, git_repo, path_str, Fixture};
use proptest::prelude::*;
use std::collections::HashSet;
use std::path::Path;

/// A file name with what git quotes, what a pathspec reads and what looks like a rename.
fn name() -> impl Strategy<Value = String> {
    prop_oneof![
        "[*?]{1,2}",
        "\\[[a-c]{1,2}\\]",
        ":[a-c!/]{0,1}[a-c]",
        "[abc][abc *?\"'\\\\\t\näß😀]{0,6}[abc]",
        "[abc]{1,2} -> [abc]{1,2}",
    ]
    .prop_map(|n| n.replace('/', "_"))
    // Windows has no such names; and a name there does not differ by its case only.
    .prop_filter("no name on Windows", |n| {
        !cfg!(windows)
            || !n.contains(|c: char| "\\:*?\"<>|".contains(c) || c.is_control() || c.is_uppercase())
                && !n.ends_with([' ', '.'])
    })
}

fn names(n: usize) -> impl Strategy<Value = Vec<String>> {
    proptest::collection::hash_set(name(), n).prop_map(|s| s.into_iter().collect())
}

fn status(root: &Path) -> Vec<GitFile> {
    get_git_status(path_str(root)).files
}

fn entry(root: &Path, path: &str) -> Option<GitFile> {
    status(root).into_iter().find(|f| f.path == path)
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    Untracked,
    Edited,
    Staged,
    Renamed,
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        Just(Change::Untracked),
        Just(Change::Edited),
        Just(Change::Staged),
        Just(Change::Renamed)
    ]
}

/// What a file of the test holds: enough of its own that git never pairs two of them.
fn text(n: usize) -> String {
    (0..12).map(|l| format!("file {n} line {l}\n")).collect()
}

proptest! {
    /// Bug: git quotes a name with a space, a quote or an umlaut, and joins a rename as
    /// `old -> new`. The panel showed the quoted name and found no diff for it. Every entry comes
    /// back exactly as git has it, whatever is in its name.
    #[test]
    fn a_status_reads_back_every_name(
        files in proptest::collection::vec(
            ("[MADTU ?]", "[MDTU ?]", "[^\0]{1,20}", proptest::option::of("[^\0]{1,20}")), 0..8),
        ahead in 0u32..50, behind in 0u32..50,
    ) {
        let mut out = format!("## main...origin/main [ahead {ahead}, behind {behind}]\0");
        for (x, y, path, orig) in &files {
            match orig {
                Some(orig) => out.push_str(&format!("R{y} {path}\0{orig}\0")),
                None => out.push_str(&format!("{x}{y} {path}\0")),
            }
        }
        let read = parse_porcelain(&out);
        prop_assert_eq!((read.branch.as_str(), read.ahead, read.behind), ("main", ahead, behind));
        let read: Vec<_> = read.files.into_iter().map(|f| (f.path, f.orig_path)).collect();
        let want: Vec<_> = files.into_iter().map(|(_, _, path, orig)| (path, orig)).collect();
        prop_assert_eq!(read, want);
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(12))]

    /// Bug: a file whose name has a space, an umlaut, a quote or ` -> ` had no diff, the files of
    /// a new folder were one entry without a name, and from a subfolder no path was found. Every
    /// changed file is listed by its own name and has a diff that shows its own text.
    #[test]
    fn every_changed_file_is_listed_and_has_its_diff(
        names in names(3), changes in proptest::array::uniform3(change()),
        folder in any::<bool>(), from_folder in any::<bool>(),
    ) {
        let fx = Fixture::new();
        let Some(root) = git_repo(&fx.home().join("repo")) else { return Ok(()) };
        for dir in ["sub", "new"] {
            fs::create_dir(root.join(dir)).unwrap();
        }
        // A folder with nothing but new files in it, or one that git knows.
        let at = |n: usize| match (folder, changes[n]) {
            (false, _) => names[n].clone(),
            (_, Change::Untracked) => format!("new/{}", names[n]),
            _ => format!("sub/{}", names[n]),
        };
        for (n, change) in changes.iter().enumerate() {
            if *change != Change::Untracked {
                let old = if *change == Change::Renamed { format!("old{n}") } else { at(n) };
                fs::write(root.join(&old), text(n)).unwrap();
                prop_assert!(git(&root, &["--literal-pathspecs", "add", "--", &old]));
            }
        }
        git(&root, &["commit", "-q", "-m", "files"]);
        for (n, change) in changes.iter().enumerate() {
            let path = at(n);
            if *change == Change::Renamed {
                let moved = git(&root, &["mv", "--", &format!("old{n}"), &path]);
                prop_assert!(moved);
            }
            if *change != Change::Renamed {
                fs::write(root.join(&path), format!("{}new\n", text(n))).unwrap();
            }
            if *change == Change::Staged {
                prop_assert!(git(&root, &["--literal-pathspecs", "add", "--", &path]));
            }
        }
        let listed: HashSet<String> = status(&root).into_iter().map(|f| f.path).collect();
        let want: HashSet<String> = (0..names.len()).map(at).collect();
        prop_assert_eq!(listed, want);
        let cwd = path_str(&if from_folder { root.join("sub") } else { root.clone() });
        for (n, change) in changes.iter().enumerate() {
            let (mode, part) = match change {
                Change::Untracked => ("untracked", format!("+file {n} line 0\n")),
                Change::Edited => ("unstaged", format!(" file {n} line 11\n+new\n")),
                Change::Staged => ("staged", format!(" file {n} line 11\n+new\n")),
                Change::Renamed => ("staged", format!("rename from old{n}\n")),
            };
            let diff = git_diff(cwd.clone(), at(n), mode.into()).unwrap();
            prop_assert!(diff.contains(&part), "{change:?} {:?}: {diff}", names[n]);
            prop_assert_eq!(diff.matches("diff --git").count(), 1, "{}", diff);
        }
    }

    /// Bug: a name such as `*` or `[ab]` was read as a pattern, so staging or discarding that one
    /// file did it to others too, and half of a rename stayed behind. An action changes the entry
    /// it was asked for, both sides of a rename, and nothing else.
    #[test]
    fn an_action_reaches_only_its_own_file(
        names in names(4), changes in proptest::array::uniform4(change()), from_folder in any::<bool>(),
    ) {
        let fx = Fixture::new();
        let Some(root) = git_repo(&fx.home().join("repo")) else { return Ok(()) };
        fs::create_dir(root.join("sub")).unwrap();
        let cwd = path_str(&if from_folder { root.join("sub") } else { root.clone() });
        for (n, change) in changes.iter().enumerate() {
            let old = match change {
                Change::Untracked => continue,
                Change::Renamed => format!("old{n}"),
                _ => names[n].clone(),
            };
            fs::write(root.join(&old), text(n)).unwrap();
            prop_assert!(git(&root, &["--literal-pathspecs", "add", "--", &old]));
        }
        git(&root, &["commit", "-q", "-m", "files"]);
        for (n, change) in changes.iter().enumerate() {
            if *change == Change::Renamed {
                let moved = git(&root, &["mv", "--", &format!("old{n}"), &names[n]]);
                prop_assert!(moved);
            } else {
                fs::write(root.join(&names[n]), format!("{}new\n", text(n))).unwrap();
            }
            if *change == Change::Staged {
                prop_assert!(git(&root, &["--literal-pathspecs", "add", "--", &names[n]]));
            }
        }
        for (n, change) in changes.iter().enumerate() {
            let (path, old) = (&names[n], format!("old{n}"));
            let others = |root: &Path| {
                let mut all: Vec<String> = status(root).iter()
                    .filter(|f| f.path != *path && f.path != old)
                    .map(|f| format!("{f:?}")).collect();
                all.sort();
                all
            };
            let before = others(&root);
            let paths = vec![path.clone()];
            match change {
                Change::Edited | Change::Untracked => {
                    git_stage(cwd.clone(), paths.clone()).unwrap();
                    prop_assert_eq!(entry(&root, path).map(|f| f.unstaged), Some(" ".into()));
                    prop_assert_eq!(others(&root), before.clone());
                    git_unstage(cwd.clone(), paths).unwrap();
                }
                Change::Staged | Change::Renamed => {
                    git_unstage(cwd.clone(), paths.clone()).unwrap();
                    prop_assert!(entry(&root, path).is_some_and(|f| " ?".contains(&f.staged)));
                    prop_assert!(entry(&root, &old).is_none_or(|f| f.staged == " "));
                    prop_assert_eq!(others(&root), before.clone());
                    let mut again = paths;
                    if *change == Change::Renamed {
                        again.push(old.clone());
                    }
                    git_stage(cwd.clone(), again).unwrap();
                }
            }
            prop_assert_eq!(others(&root), before.clone());
            let mode = match change {
                Change::Untracked => "untracked",
                Change::Edited => "unstaged",
                _ => "staged",
            };
            git_discard(cwd.clone(), path.clone(), mode.into()).unwrap();
            prop_assert!(entry(&root, path).is_none());
            prop_assert!(entry(&root, &old).is_none());
            prop_assert_eq!(others(&root), before);
        }
    }

    /// Bug: discarding the changes of a file that was also staged wiped the staged change with
    /// them, and both rows showed the same diff. Each row is about its own change only.
    #[test]
    fn staged_and_unstaged_changes_stay_apart(
        head in "[a-m]{1,8}", staged in "[n-z]{1,8}", edited in "[A-Z]{1,8}", staged_row in any::<bool>(),
    ) {
        let fx = Fixture::new();
        let Some(root) = git_repo(&fx.home().join("repo")) else { return Ok(()) };
        let (cwd, file) = (path_str(&root), root.join("f"));
        let read = || fs::read_to_string(&file).unwrap();
        fs::write(&file, format!("{head}\n")).unwrap();
        prop_assert!(git(&root, &["add", "f"]) && git(&root, &["commit", "-q", "-m", "f"]));
        fs::write(&file, format!("{staged}\n")).unwrap();
        prop_assert!(git(&root, &["add", "f"]));
        fs::write(&file, format!("{edited}\n")).unwrap();
        let change = |old: &str, new: &str| format!("-{old}\n+{new}\n");
        let diff = |mode: &str| git_diff(cwd.clone(), "f".into(), mode.into()).unwrap();
        prop_assert!(diff("staged").ends_with(&change(&head, &staged)));
        prop_assert!(diff("unstaged").ends_with(&change(&staged, &edited)));
        if staged_row {
            git_discard(cwd, "f".into(), "staged".into()).unwrap();
            prop_assert_eq!(read(), format!("{head}\n"));
            prop_assert!(entry(&root, "f").is_none());
        } else {
            git_discard(cwd.clone(), "f".into(), "unstaged".into()).unwrap();
            prop_assert_eq!(read(), format!("{staged}\n"));
            prop_assert!(diff("staged").ends_with(&change(&head, &staged)));
        }
    }

    /// Bug: the panel's look at a repository wrote its index, so an agent's commit at the same
    /// moment failed on the lock. Reading leaves the index as it is.
    #[test]
    fn reading_never_writes_the_index(reads in proptest::collection::vec(0u8..4, 1..5), age in 1u64..100_000) {
        prop_assert_eq!(wrote_the_index(&reads, age), None);
    }

    /// The same with the diff of a file that was touched and is as before, which the panel asks
    /// for when a change it listed was taken back.
    #[test]
    fn a_diff_never_writes_the_index(reads in proptest::collection::vec(0u8..5, 1..5), age in 1u64..100_000) {
        prop_assert_eq!(wrote_the_index(&reads, age), None);
    }
}

/// The first of `reads` that changes the index of a repository in which git wants to note that
/// a file has another time and the same text.
fn wrote_the_index(reads: &[u8], age: u64) -> Option<u8> {
    let fx = Fixture::new();
    let root = git_repo(&fx.home().join("repo"))?;
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(age);
    fx.set_mtime(&root.join("README.md"), old);
    let index = || {
        let index = root.join(".git/index");
        let as_file = ottiri_platform::files::fingerprint(&index).unwrap();
        (as_file, fs::read(index).unwrap())
    };
    let before = index();
    let cwd = path_str(&root);
    let diff = |mode: &str| drop(git_diff(cwd.clone(), "README.md".into(), mode.into()));
    reads.iter().copied().find(|read| {
        match read {
            0 => drop(get_git_status(cwd.clone())),
            1 => drop(get_git_log(cwd.clone(), None)),
            2 => drop(list_git_branches(cwd.clone())),
            3 => diff("staged"),
            _ => diff("unstaged"),
        }
        index() != before
    })
}
