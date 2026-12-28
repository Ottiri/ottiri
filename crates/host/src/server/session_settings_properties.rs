//! Properties of the kept session settings that fixed bugs left behind.

use super::*;
use proptest::prelude::*;
use std::collections::HashMap;

const MAX: usize = 4;
const MAX_BYTES: usize = 100;

/// What the user gave a session, `None` for nothing.
type Set = Option<(bool, Vec<String>)>;

#[derive(Clone, Debug)]
struct Use {
    agent: usize,
    session: usize,
    cwd: usize,
    skip: bool,
    params: Vec<String>,
    raw: bool,
}

fn uses() -> impl Strategy<Value = Use> {
    let params = prop::sample::select(vec![
        vec![],
        vec!["--model opus"],
        vec!["--model haiku", "--verbose"],
    ]);
    (
        0usize..3,
        0usize..3,
        0usize..2,
        any::<bool>(),
        params,
        prop::bool::weighted(0.1),
    )
        .prop_map(|(agent, session, cwd, skip, params, raw)| Use {
            agent,
            session,
            cwd,
            skip,
            raw,
            params: params.into_iter().map(String::from).collect(),
        })
}

impl Use {
    fn agent(&self) -> &'static str {
        ["claude", "codex", "pi"][self.agent]
    }
    fn cwd(&self) -> &'static str {
        ["/w", "/other"][self.cwd]
    }
    fn session(&self) -> String {
        format!("s{}", self.session)
    }
    fn spec(&self) -> LaunchSpec {
        LaunchSpec {
            agent: Some(self.agent().into()),
            shell_mode: Some(if self.raw {
                "raw".into()
            } else {
                self.agent().into()
            }),
            session_id: Some(self.session()),
            cwd: self.cwd().into(),
            skip_permissions: Some(self.skip),
            startup_parameters: Some(self.params.clone()),
            ..Default::default()
        }
    }
    /// Pi's session ids mean something only in their Project.
    fn key(&self) -> (usize, usize, usize) {
        (
            self.agent,
            self.session,
            if self.agent == 2 { self.cwd } else { 0 },
        )
    }
}

proptest! {
    /// Bug: a session that was opened again started without the settings the user had given it, or
    /// with those of another session. What is kept is the last thing set for exactly that
    /// session, also after a restart, and it does not grow without end.
    #[test]
    fn a_session_keeps_the_last_settings_it_ran_with(all in prop::collection::vec(uses(), 1..25)) {
        let mut s = SessionSettings::new(MAX, MAX_BYTES);
        let mut last: HashMap<(usize, usize, usize), Set> = HashMap::new();
        for u in &all {
            let had = s.list();
            let changed = s.remember(&u.spec());
            if u.raw {
                prop_assert!(!changed && s.list() == had);
                continue;
            }
            let set = u.skip || !u.params.is_empty();
            last.insert(u.key(), set.then(|| (u.skip, normalize(Some(u.params.clone())).unwrap_or_default())));
            prop_assert_eq!(changed, s.list() != had);
            // The one just used is there, whatever had to go for it.
            let e = s.get(u.agent(), &u.session(), u.cwd());
            prop_assert_eq!(e.is_some(), set);
            let kept = s.list();
            prop_assert!(kept.len() <= MAX && kept.iter().map(bytes).sum::<usize>() <= MAX_BYTES);
            // Nothing else changes, but the oldest go when there is no room.
            let others = |l: &[PersistedSessionSettings]| {
                let mut l = l.to_vec();
                l.retain(|e| {
                    let key = (e.agent.as_str(), e.session_id.as_str());
                    key != (u.agent(), u.session().as_str()) || (u.agent == 2 && e.cwd != u.cwd())
                });
                l
            };
            let (before, now) = (others(&had), others(&kept));
            prop_assert!(before.ends_with(&now));
            if let Some(gone) = (before.len() - now.len()).checked_sub(1).map(|n| &before[n]) {
                let all = kept.iter().chain([gone]).map(bytes).sum::<usize>();
                prop_assert!(kept.len() == MAX || all > MAX_BYTES);
            }
            for e in &kept {
                let agent = ["claude", "codex", "pi"].iter().position(|a| *a == e.agent).unwrap();
                let key = (agent, e.session_id[1..].parse().unwrap(), usize::from(agent == 2 && e.cwd == "/other"));
                prop_assert_eq!(last.get(&key), Some(&Some((e.skip_permissions, e.startup_parameters.clone()))));
            }
            prop_assert_eq!(SessionSettings::from_loaded(kept, MAX, MAX_BYTES), s.clone());
        }
    }
}
