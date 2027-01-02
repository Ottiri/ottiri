# A project manager may start sessions in its Project

One agent can run a Project together with the user: it starts others, gives them work and looks at
what comes back. It needed Control for that, which reaches every session on every computer. So the
role **Project manager** is the one role that gives a right, and a narrower one.

**What it may do.** Start a session in its own Project, with any role except this one, and close a
session that it started itself. It never starts one that skips permission prompts. It changes no
rights, roles, switches or membership, and it closes no session of the user. All of it works only
while the agents of the Project may communicate (ADR-0019).

**Who it is.** A person's device alone gives the role. An agent with Control cannot, also not to
another agent. The Project's entry in the shared list names the session, so a Project has at most
one, and the later choice wins. Taking the role away, deleting the Project or turning its switch off
ends the right at once, also for what already waits: each effect asks again. A project manager that is moved to
another Project is none any more, in either.

**Which sessions it started.** The Host of a session keeps who started it, as a key that the
starter keeps when it is resumed in another Terminal. No client can set either. Another project manager of the same
Project has no right over the sessions of the one before.

**Permission prompts.** A second switch of the Project, off until a person turns it on, lets it
answer the prompts of the sessions that it started. The last answers stay with the session, for the
user to read. Its own prompts and everybody else's stay with the user.

**Who is told.** When such a session finishes, its project manager is told and the user is not. The
user is told of a prompt that only they can answer, also when Ottiri cannot read its options, and of
each other report that did not reach the project manager: after a minute when it does not run, after
ten when it is busy or its computer is out of reach, and at once when it loses its role. For a question
these times run on after it was told, until it has answered. So every question is for one of the two. A finish goes to the project manager, and the user hears the end of what
they asked for (ADR-0021). What a restart interrupted is reported to it too. The list shows the sessions as always.

**Across Hosts.** The Host of the new session decides, with its own copy of the list, and takes from
the calling Host only which Terminal calls. An older Host knows no project manager and refuses.

## Considered Options

- **Control for the agent that runs a Project.** Rejected: it reaches the sessions of every other
  Project, and can change rights.
- **A role that an agent with Control can give.** Rejected: one agent could then give another the
  right to start more of them, with no person in between.
- **A fixed order of work, such as sprints or issues.** Rejected: the user talks with it. Its role says
  what it is for, and the user can change that text.
- **Let it answer prompts always.** Rejected: a prompt is the user's own decision until they give it away.

## Consequences

- When its entry was made before its computer was in a Ring, other Hosts do not know where it is. Its
  own Host adds that when it joins one.
- An older Ottiri that changes the Project's entry drops the project manager and the switch. Nobody
  gains a right by that.
- Codex reads its list of tools once, when it starts. It always has those of a project manager, and
  the Host refuses them without the role.
