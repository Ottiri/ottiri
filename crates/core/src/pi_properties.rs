//! Properties of the Pi readers that fixed bugs left behind.

use super::*;
use crate::testutil::{path_str, Fixture};
use proptest::prelude::*;

proptest! {
    /// Bug: on a disk that ignores case, `AGENTS.md` and `AGENTS.MD` are one file and both were
    /// listed. One file is listed once under each kind of name; two files stay two.
    #[test]
    fn an_instruction_file_is_listed_once(
        // For each name: no file, or which of three files it is.
        files in proptest::array::uniform4(proptest::option::of(0usize..3)), global in any::<bool>(),
    ) {
        let fx = Fixture::new();
        let project = fx.home().join("p");
        let dir = if global { fx.home().join(".pi/agent") } else { project.clone() };
        for d in [&dir, &project, &fx.home().join("content")] {
            fs::create_dir_all(d).unwrap();
        }
        let names = ["AGENTS.md", "AGENTS.MD", "CLAUDE.md", "CLAUDE.MD"];
        let mut want = HashSet::new();
        for (name, file) in names.iter().zip(files) {
            let Some(file) = file else { continue };
            let content = fx.home().join("content").join(file.to_string());
            if !content.exists() {
                fs::write(&content, "x").unwrap();
            }
            // On a disk that does not tell AGENTS.md from AGENTS.MD the first one stays.
            if dir.join(name).exists() {
                continue;
            }
            fs::hard_link(&content, dir.join(name)).unwrap();
            want.insert((name.to_lowercase(), file));
        }
        let title = if global { "Global instructions" } else { "Project instructions" };
        let context = get_pi_context(&fx.ctx(), path_str(&project));
        let listed = context.sections.iter().filter(|s| s.title == title).map(|s| s.items.len()).sum::<usize>();
        prop_assert_eq!(listed, want.len());
    }
}
