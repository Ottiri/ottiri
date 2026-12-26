# Security

Report a vulnerability privately with **Report a vulnerability** on the Security tab of this repository. Do not open a public issue. Say which version you use, what an attacker needs and what they gain. Steps to reproduce help most.

The newest version gets the fixes.

[RELAY.md](crates/protocol/RELAY.md) and [PUSH.md](crates/protocol/PUSH.md) describe what the Relay and the push gateway can and cannot see. The [ADRs](docs/adr) name the limits that we accept. One matters most: rights between agents guard against an agent that errs or was misled, not against a hostile program that runs as your user.
