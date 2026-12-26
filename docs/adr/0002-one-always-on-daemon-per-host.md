# One always-on Daemon per Host, upgraded only when the user chooses

A Host runs exactly one Daemon per profile, and Desktops of different versions share it. Several Daemons would split a Host's Terminals into separate worlds and break ADR-0001.

The Daemon runs on its own and the Desktop window is a viewer onto it: a computer with a screen is a headless machine plus a window. Closing the window ends nothing, and the next launch shows the same Terminals again. Ending a Terminal is a separate action. The window starts the Daemon when none runs. A headless machine starts it itself, for example as a systemd service.

A new build is installed beside the running one, and the switch happens when the user asks for it: Terminals restart and agents resume their sessions.

## Considered Options

- **A Daemon that ends with the window.** Rejected: one platform would have several ways to run, to pair and to fail.
- **The newest Desktop replaces the Daemon immediately.** Rejected: it kills agents mid-task on every Desktop because one of them updated.
- **Handing the open terminals and their scrollback to the new Daemon.** Deferred, not rejected: upgrades without interruption are possible on Unix (SCM_RIGHTS), but too complex for the first version.
