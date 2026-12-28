//! Properties of starting and continuing sessions that fixed bugs left behind.

use super::*;
use proptest::prelude::*;

fn options() -> impl Strategy<Value = Options> {
    (any::<bool>(), "(--model [a-z]{1,5}|--chrome|)").prop_map(|(skip_permissions, parameters)| {
        Options {
            skip_permissions,
            parameters,
        }
    })
}

proptest! {
    /// Bug: a past session was continued with what the dialog held for a new one, so an agent
    /// could go on without asking for permission.
    #[test]
    fn a_past_session_keeps_its_own_options(
        agent in prop::sample::select(AGENTS.to_vec()),
        id in "[a-z0-9-]{1,12}",
        title in ".{0,12}",
        options in options(),
    ) {
        let past = Past { id: id.clone(), agent: agent.into(), title, timestamp: String::new() };
        let (spec, _) = Start::Agent(agent, Some(past), options.clone()).launch("/p");
        prop_assert_eq!(spec.agent_session(), Some((agent, id.as_str())));
        prop_assert_eq!((spec.skip_permissions, spec.startup_parameters), (None, None));
        // A new one gets them.
        let (spec, _) = Start::Agent(agent, None, options.clone()).launch("/p");
        let skips = options.skip_permissions && can_skip(agent);
        prop_assert_eq!(spec.skip_permissions, skips.then_some(true));
        prop_assert_eq!(spec.startup_parameters.is_some(), !options.parameters.is_empty());
    }

    /// Bug: a project with a dot or an underscore in its path showed no past sessions: its
    /// folder in the agent's storage was looked for under another name.
    #[test]
    fn a_project_is_found_in_the_storage_of_the_agent(path in "(/[a-zA-Z0-9._ é-]{1,8}){1,4}") {
        let name = encoded(&path);
        prop_assert_eq!(name.chars().count(), path.chars().count());
        for (kept, c) in name.chars().zip(path.chars()) {
            prop_assert_eq!(kept, if c.is_ascii_alphanumeric() { c } else { '-' });
        }
    }
}
