# A Host keeps its agents updated, in the way each was installed

Agents get new models and fixes every few days, and a Host that nobody logs in to stays behind. Every Host therefore looks once an hour for new versions of Claude Code, Codex and Pi and updates them. A person can switch this off for each Host. Ottiri itself still updates only when it is asked (ADR-0015).

**The way it was installed stays.** Ottiri finds out who owns the command that a new session would start: the agent's own installer, npm, mise or Homebrew. It updates with that and never puts a second copy beside it. What belongs to the system's package manager, needs other rights or was installed in an unknown way is only reported.

**A person can give commands instead.** For each agent on each Host they can set commands that replace Ottiri's way. They run as the account of the Host, in its home folder. This account and a Desktop of the Ring may set them, because both can already run any program there. An agent has no tool for it, a process inside a Terminal is refused (ADR-0012), and a Mobile cannot ask.

**Open sessions go on.** An update never waits for an agent to be idle, since some Hosts are never idle. With npm each version gets a folder of its own, is started once as a test, and only then the command moves to it. A folder is removed when no process uses it and it is not the way back. A session says when it runs an older version than a new one would.

**A failed update changes nothing.** The reason is shown on the Host, and the same version is tried again after twelve hours or when a person asks. A manager that has nothing newer yet is no failure and is asked again an hour later.

The code is in `crates/agent-updates` and `crates/host/src/server/agent_updates.rs`.

## Considered Options

- **One way for all, with Ottiri's own copies.** Rejected: a terminal outside Ottiri would run another version than a session inside it.
- **Waiting until no agent works.** Rejected: a Host that works all night would never update.
- **Moving the default model to the newest one.** Left out: that is a setting of the agent.

## Consequences

- Going back to the version before works only with npm. The other ways do not keep it.
- Another program that updates the same agents on a Host has to stop.
