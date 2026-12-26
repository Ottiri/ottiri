# The Ring is how machines meet

Ottiri exists so that one person sees every coding session on every machine they own, on every screen they own. "Add a machine" means pairing it into the Ring, once, and then every device sees it. Joining has to be easy and impossible to get half-wrong:

- **Two steps, no confirmation on the new machine.** The new machine shows a Device Code, in its window or with the headless `pair` command. The user types it on any device already in the Ring, the Mobile included. A machine can be adopted only while it shows its code, which stops strangers from capturing an unpaired Ottiri by guessing words.
- **Remove is one action.** Any computer Desktop or Mobile may remove any machine, itself included, with immediate effect. A removed machine says so and can join again. Removing needs a reachable Relay and queues nothing.
- **A Ring keeps its Relay.** The Relay is chosen when the Ring is created and never changes. To use another one, each device leaves its Ring and joins a new one, so every device decides for itself whom it trusts.
- **No sessions other devices cannot see.** A Daemon that cannot start is a plain error, never a silent fallback to Terminals inside the window.

## SSH is an extra

A Desktop can also save a Host that it reaches over SSH. Only that Desktop sees it, and nothing in the main experience depends on it. The Daemon listens only on a Unix socket. The Desktop runs the system `ssh` with `ottirid connect`, which joins the SSH session's stdio to that socket. Authentication, encryption, host-key trust, jump hosts and `~/.ssh/config` aliases are therefore all SSH's, and no port opens. The Desktop joins only a Host that already runs. It never installs or starts one over SSH.

## Considered Options

- **A consent card on the joining machine.** It defends against someone who reads the code off the screen and adopts the machine into their own Ring. But it shows only names that the attacker chooses, and it needs most of an adoption state machine.
- **Only computers may remove devices.** Rejected: a stolen laptop with only a phone at hand needs removal from the Mobile. An unlocked stolen phone can then remove machines, which costs re-pairing and grants no access.
- **A function that moves a Ring to another Relay.** Rejected: devices that are offline during the move, or whose old Relay is already gone, would be left behind.
- **A Daemon that listens on TCP.** Rejected: it means owning certificates, tokens and revocation and exposing a port on every Host.
- **An SSH client inside Ottiri.** Rejected: it would ignore the user's `~/.ssh/config`, agent, hardware keys and ProxyJump.
