//! Shows how the agents of this account were installed. `update AGENT VERSION` updates one.
use ottiri_agent_updates::{add, find, tidy, update, Agent, Env};

fn main() {
    let home = std::env::var_os("HOME").or(std::env::var_os("USERPROFILE"));
    let env = Env {
        vars: std::env::vars_os().collect(),
        home: home.expect("a home folder").into(),
    };
    let words: Vec<_> = std::env::args().skip(1).collect();
    if let [what, agent, version] = &words[..] {
        assert_eq!(what, "update");
        let agent = Agent::of(agent).expect("claude, codex or pi");
        let install = find(agent, &env).expect("it is not installed");
        let mut replaced = Vec::new();
        let done = update(agent, &install, version, &env, &mut |it| {
            add(&mut replaced, it)
        });
        println!("{done:?}: {replaced:?}");
        tidy(&env, &mut replaced);
    }
    for agent in Agent::ALL {
        println!("{agent:?}: {:#?}", find(agent, &env));
    }
}
