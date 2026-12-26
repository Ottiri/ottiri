# Updates are signed, act on the machine and travel over the Ring

A headless machine runs the Daemon alone, and nobody logs in to it to install the next version. A Desktop therefore offers to update each machine of the Ring that runs an older build, one or all at once.

**Every published build is signed.** With checksums alone, whoever controls the release server could ship a build. One minisign key signs what the release server offers. The public key is compiled in (`OTTIRI_UPDATE_PUBKEY`), and a downloaded build is installed only when its signature and its checksums verify. A build compiled without a key accepts no download. A build that a Desktop of the Ring, or the same account over SSH, sends to a Host needs no signature: whoever can do that can already run any program there.

**Downloads have their own name.** They come from `get.ottiri.com`, never from the Relay. The Relay is untrusted by design and a program is fully trusted, so they must not share a name or a codebase.

**An update acts on the machine.** An Ottiri build is the Desktop and the Host together, or the Host alone on a machine without a screen. An update puts the new build in a folder of its own beside the running one, restarts the Host as that build, and opens the window again.

**The new build runs on trial.** A watchdog of the old build waits until the new one answers and has reached its Ring again, and otherwise puts the old build back. A failed download leaves the running Daemon untouched.

**A Host need not reach the release server.** The asking Desktop then sends the build over the link. A build that failed its checks is not replaced this way: that failure is shown.

**A newer commit decides.** `ottiri` and `ottirid` compare builds by their commit time and never install an older one.

The code is in `crates/host/src/server/host_update.rs`.

## Considered Options

- **Checksums only.** Rejected: it leaves the release server fully trusted.
- **Replacing the running program in place.** Rejected: a crash could leave a partial file, and there would be no way back.

## Consequences

- Losing the private key ends updates for every installed machine. They must be reinstalled by hand.
- Whoever publishes their own builds needs their own key and compiles its public half in.
