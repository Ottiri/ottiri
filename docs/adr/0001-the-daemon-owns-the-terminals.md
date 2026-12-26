# A Host's Terminals are owned by its Daemon, not by any Desktop

The Daemon owns the set of Terminals and every connected Desktop mirrors it. A Terminal opened from one Desktop appears on all of them, ending it ends it everywhere, and a Desktop that disconnects or quits ends nothing. The Daemon also saves how each Terminal was launched. After its own restart it launches them again with the agent's resume flag, so a Host survives reboots. This holds for the Desktop's own machine too: it is a Host like any other.

The goal is location transparency: a session on another machine should look and behave like a local one.

## Considered Options

- **Terminals owned by the window.** Rejected: two Desktops would disagree about what is running, and a Desktop that was offline when a Terminal was closed elsewhere would bring the session back.
