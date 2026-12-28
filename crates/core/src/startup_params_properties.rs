//! Properties of Startup Parameters.

use super::*;
use crate::launch::check_startup_parameters;
use proptest::prelude::*;

/// An option that takes a credential, written in any way its agent reads, and the agent.
fn credential() -> impl Strategy<Value = (&'static str, String, String)> {
    let keys = prop::sample::select(vec![
        "model_providers.x.api_key",
        "experimental_bearer_token",
        "mcp_servers.m.http_headers",
        "a.\"client_secret\"",
        "db.password",
    ]);
    ("SECRET[a-z0-9]{4}", keys, 0usize..8, "|'|\"").prop_map(|(value, key, form, q)| {
        let v = format!("{q}{value}{q}");
        let (agent, entry) = match form {
            0 => ("pi", format!("--api-key {v}")),
            1 => ("pi", format!("--api-key={v}")),
            2 => ("pi", format!("\"--api-key\" {v}")),
            3 => ("codex", format!("-c {key}={v}")),
            4 => ("codex", format!("-c{key}={v}")),
            5 => ("codex", format!("--config {key}={v}")),
            6 => ("codex", format!("--config={key}={v}")),
            _ => ("codex", format!("-c '{key} = {value}'")),
        };
        (agent, entry, value)
    })
}

proptest! {
    /// Not a bug that shipped, but the place for one: refusals are shown on every device. Whatever
    /// else is wrong with an entry, such as a quote that is not closed or a shell that takes no
    /// parameters, no refusal ever holds the credential.
    #[test]
    fn a_refusal_never_shows_a_credential(
        (agent, entry, value) in credential(),
        before in prop::sample::select(vec!["", "--search ", "word ", "-- ", "--yolo ", "--resume "]),
        after in prop::sample::select(vec!["", " --", " 'open", " \"open", " \\", " --resume", " exec", "\n", "\0"]),
        others in proptest::collection::vec(prop::sample::select(vec!["--search", "word", "'open", "--session x", ""]), 0..3),
        at in any::<prop::sample::Index>(), raw in any::<bool>(), long in any::<bool>(),
    ) {
        let mut entry = format!("{before}{entry}{after}");
        if long {
            entry.push_str(&" x".repeat(STARTUP_PARAMETER_MAX_BYTES));
        }
        let mut list: Vec<String> = others.iter().map(|o| o.to_string()).collect();
        list.insert(at.index(list.len() + 1), entry.clone());
        let spec = LaunchSpec {
            agent: Some(agent.into()), cwd: "/p".into(), shell_mode: raw.then(|| "raw".into()),
            startup_parameters: Some(list.clone()), ..Default::default()
        };
        let refusal = check_startup_parameters(&spec).unwrap_err();
        prop_assert!(!refusal.contains(&value), "{refusal}");
        let refusal = words(agent, &list).unwrap_err();
        prop_assert!(!format!("{refusal:?}").contains(&value), "{refusal:?}");
        prop_assert!(!shown(agent, &entry).contains(&value));
    }
}
