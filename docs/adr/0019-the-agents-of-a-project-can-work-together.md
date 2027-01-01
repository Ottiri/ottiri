# The agents of a Project can work together

A person gives each Link by itself (ADR-0012). For a team of four agents that is twelve Links, and
more for each session that starts later. A Project has one switch instead: **Let agents in this
project communicate**. It is off until a person turns it on.

**What it gives.** While it is on, every agent Terminal of the Project may do to every other one what
a Link allows, except the two commands, which could make a teammate forget its work: send, read and
wait. It never includes Answer prompts. It is no Link and is kept nowhere as one: each use asks again
whether both Terminals are in the same Project and whether its switch is on. So turning it off ends
it at once and leaves the Links of a person alone.

**Who is in the Project.** Every agent Terminal that is listed in it. A suggestion can be changed by
an agent, who can give its folder another Git remote (ADR-0018). So a Terminal keeps the suggestion
of its start, in the list too. Later only a person or an agent with Control moves it, and no agent
moves itself.

**Who turns it on.** A person's device alone. An agent with Control can organise Projects but not
change the switch, and a Host does not learn from another Host that it is on. The switch is part of
the Project's entry in the shared list: the later change wins. An older Ottiri that changes the entry
drops the switch, which turns it off.

**Across Hosts.** The target's Host decides, with its own copy of the switch and its own record of
the target's Project. Which Project the calling Terminal is in, it takes from the calling Host, as it
takes from it which Terminal calls. A Host that was taken over could so reach the agents of Projects
whose switch is on, and no others.

**What an agent is told.** Its role and how a team works stand in the instructions of Ottiri's MCP
server, which every agent reads when it starts. Who is in the team it looks up each time, because
that changes. An agent that runs already gets one typed line when its role changes. The tools of a
team are always listed: Codex reads the list only when it starts, and the switch can come later.

## Considered Options

- **Make the Links when the switch is turned on.** Rejected: each new session, move and Host that was
  off would leave some missing or too many, and a person's own Links could not be told apart.
- **Only Terminals whose Project somebody chose.** Rejected: some listed in the Project could then not
  talk, and nobody would see why.
- **Let the target's Host ask a person's device who is in the Project.** Rejected: nothing would work
  while no device is connected.
- **A limit on messages between agents.** Rejected: it stops good work at night. The switch is the limit.
- **Tell agents through their hooks.** Rejected: Codex runs a hook only after a person has reviewed it,
  again after each change.

## Consequences

- A message from another computer that waits for a busy agent is still typed when its sender leaves
  the Project or closes meanwhile. Turning the switch off stops it.
- Deleting a Project, or joining it into another one, turns its own switch off. Nobody else brings it
  back.
- On a computer that is only reached over SSH, the switch and the roles are those of its own people.

- A session that started outside a repository stays without a Project when its folder becomes one,
  until a person moves it or a new session starts there.
- A Host that has not been connected to a person's device since the change still has the old switch.
