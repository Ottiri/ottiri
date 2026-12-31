# A Project belongs to the session, and every Host keeps the list

A Project is a piece of work that a person wants to see together, on any number of Hosts. It was a folder on one Host before. That split one repository over two computers, and it could not tell apart two agents that lead different work from the same folder.

**The session has the Project, the folder suggests it.** Folders with the same Git remote suggest the same Project on every Host. Whoever starts a Terminal can choose another one or none. The choice is kept with the agent session. A Terminal for which nothing was chosen follows the suggestion, also when repositories are joined later. When a Project is deleted, its Terminals have none.

**Every Host of the Ring keeps a copy of the list**: the names of the Projects and the repositories and folders in them. Desktops and Mobiles carry changes from one Host to the others when they are connected to both. Each entry is merged on its own, and the later change wins. A Host that is reached only over SSH can belong to another Ring, so it gets only the Projects of its own Terminals.

**A Project gives no rights.** An agent can change a Git remote, and with it a suggestion. Whatever gives rights to the Terminals of a Project must not rest on the suggestion alone. A person may organise Projects, and so may an agent with Control, except that no agent moves its own Terminal.

## Considered Options

- **The list in the Roster.** Rejected: the Relay would read the names, and each rename would be a change of membership.
- **One Host that owns the list.** Rejected: nothing could be changed while it is off.
- **Daemons that exchange the list as Peers.** Rejected: a Peer acts only for one Terminal and its rights (ADR-0012).
- **The list only on each Desktop and Mobile.** Rejected: a new device would start with nothing, and a Host could not tell an agent its Project.

## Consequences

- Two Hosts can differ until a Desktop or Mobile has been connected to both.
