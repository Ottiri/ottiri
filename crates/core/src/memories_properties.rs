//! Properties of a project's memories that fixed bugs left behind.

use super::*;
use crate::testutil::{path_str, Fixture};
use proptest::prelude::*;

proptest! {
    /// Bug: Claude Code writes every character of a folder that is not a letter or digit as a
    /// dash, and we kept some. That was fixed for the sessions of a project, not here.
    #[test]
    fn memories_are_read_where_claude_code_keeps_them(folder in "[a-zA-Z0-9._ ä-]{0,12}[a-z]") {
        let fx = Fixture::new();
        let project = fx.home().join(folder);
        fs::create_dir_all(&project).unwrap();
        let filed = crate::claude::encode_project_name(&path_str(&project));
        fx.write(format!("home/.claude/projects/{filed}/memory/a.md"), "text");
        prop_assert_eq!(get_project_memories(&fx.ctx(), path_str(&project)).items.len(), 1);
    }
}
