# Machines reach each other through an untrusted Relay with end-to-end encryption

A Mobile observes and steers agents on all of its owner's machines without SSH access to them. Daemons therefore dial out to a Relay and stay connected, which also gives presence: every machine with a running Daemon shows up. The Relay only joins streams between keys of the same Ring and never sees plaintext. Devices authenticate each other by keys pinned at Pairing and encrypt end to end, so a compromised Relay (or its hosting provider) can drop traffic but cannot read or type into Terminals. Sessions are pairwise, never a shared Ring key, so removing a device from the Roster revokes exactly that device.

## Considered Options

- **Relay accounts with TLS ending at the Relay.** Rejected: whoever runs the Relay could read every keystroke and agent output.
- **The Mobile as an SSH client through a tunnel.** Rejected: it grants the phone full shell access to every machine, needs per-host SSH configuration on the phone, and cannot provide presence.
- **The SSH protocol over the Relay.** Rejected in favour of Noise: the Roster already gives each side the other's static key, so a session opens in one round trip instead of SSH's three to four through the Relay, which matters for a phone that reconnects on every wake. It also adds no server to the Daemon's attack surface.

## Consequences

- A Mobile is a remote control for agents, not a remote shell. The Daemon enforces this from the Roster role: a Mobile may open, attach to, type into, close and Relaunch agent Terminals (skip-permissions included) and read session data, but it may not open shell Terminals or use the file or git methods of `call`. An agent the phone can type into can do anything that agent can, so this limits what a stolen phone gets directly, not what an agent can do.
- The phone's real protection is its private key in the Secure Enclave or StrongBox, an app lock with biometrics after idle, and a fresh biometric confirmation for every change of an agent's skip-permissions flag or Startup Parameters. Startup Parameters can decide what the agent starts on the Host, for example an MCP server.
