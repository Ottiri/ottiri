# Ottiri vocabulary

Ottiri shows the sessions of AI coding agents (Claude Code, Codex, Pi and others) and shells from all of a person's machines in one place, on a computer and on a phone. A session on another machine looks and behaves like a local one.

This file fixes the words that the code and the documents use. The decisions behind them are in [adr/](adr/), and the wire formats in [`crates/protocol`](../crates/protocol).

## Language

### Machines and processes

**Desktop**:
The Ottiri application a person interacts with. The one for computers is `apps/desktop` (Linux). As a role in the **Roster**, "desktop" always means a computer.
_Avoid_: client, frontend

**Mobile**:
Ottiri on a phone (`apps/mobile`). It observes and steers agent **Terminals** on the **Hosts** of its **Ring**, with fewer rights than a computer **Desktop**. No agent ever runs on the phone.
_Avoid_: remote control, companion, phone client

**Host**:
A machine whose agents, files and session history Ottiri can drive.
_Avoid_: server, remote, box

**Local Host**:
The **Host** a **Desktop** runs on, reached over a local socket. Its **Terminals** live in the **Daemon**, never inside the **Desktop** process.

**Remote Host**:
Any other **Host**, reached through the **Relay** or, when a **Desktop** saved it, over SSH.

**Daemon**:
The process that serves one **Host**'s **Terminals** to any number of **Desktops** and **Mobiles**. The program is `ottirid`. It keeps everything in one private profile folder and runs on its own, whether a **Desktop** is open or not.
_Avoid_: agent (reserved for AI CLIs), server

**Host Status**:
A **Desktop**'s view of whether it can reach a **Host**: connected, reconnecting, offline, upgrade pending (the **Daemon** runs an older build), or incompatible.

### Terminals and tabs

**Terminal**:
A running process (an agent CLI or a shell) in a pseudo-terminal, owned by exactly one **Host**.
_Avoid_: session (an agent's conversation history), PTY

**Shell**:
A **Terminal** without an agent. A **Mobile** never sees one.

**Tab**:
A **Desktop**'s view of one **Terminal**. A custom name belongs to the **Terminal**'s record in the **Daemon**, so every **Desktop** and **Mobile** shows it.

**Persistent**:
A mark that a person sets on a **Terminal** that stays, so that nobody ends or removes it by accident. The **Daemon** keeps it and refuses to close such a **Terminal** unless a person confirms exactly that; an agent cannot, also not with **Control**, and it cannot remove the mark. Every other **Terminal** keeps running too when a window closes.

**Agent Status**:
What an agent **Terminal** is doing: working, needs you (a permission prompt or question), finished, or ended. Finished: the turn ended and the agent does not go on by itself. An agent that waits for its own background work, such as a compile or a subagent, is still working; something that stays on for the person, such as a dev server, does not count. The agent's hooks report it. A few changes that no hook reports are read from the screen and from the agent's processes.
_Avoid_: activity, state

**Attended**:
A **Terminal** is attended while a person is at it on a **Desktop**: the window has focus, the **Terminal** is visible, and there was keyboard or pointer activity in the last 5 minutes. The **Desktop** tells the **Daemon** so, as a lease that ends by itself.
_Avoid_: viewed, active, focused

**Request**:
What a person asks an agent **Terminal** for: a turn that read at least one message of theirs. It is over when that turn has ended and every **Letter** that came out of it is dealt with (ADR-0021).
_Avoid_: task, job, ask

**Letter**:
A message that Ottiri delivers for an agent: to another **Terminal**, as the first message of a new one, or a note of Ottiri's own. It is read when the agent's own record shows it, not when it was typed.
_Avoid_: mail, event

**Receipt**:
What the **Host** of the receiving **Terminal** knows of a **Letter**: whether it was read, whether the turn that read it is over, and which **Letters** came out of that. It holds no text.

**Notice**:
Something a person is told about a **Terminal**: what only they can do, that their **Request** is over or stopped, or that there is no news of it. The **Host** decides and keeps it, and every device shows the same ones.
_Avoid_: alert, event, message

**Seen**:
A **Notice** is seen when a person had its **Terminal** open in front of them, tapped the notification or answered, on any device. The notification then goes on all of them. What needs the person stays marked until it is answered. Delivered or swiped away is not seen.
_Avoid_: read (that is what an agent does with a **Letter**), dismissed

**Permission Prompt**:
An agent's question that blocks its turn until answered, with the options its TUI offers. Whoever answers first, on any device, wins. An answer to a prompt that is no longer current is refused. A prompt whose options cannot be read safely is shown as text only.
_Avoid_: approval dialog, confirmation

**Attach**:
To bind a view to a live **Terminal** and draw its current state.
_Avoid_: resume (an agent CLI reopening a session in a new process)

**Relaunch**:
To end a **Terminal**'s process and start it again with changed options in the same **Terminal**, resuming the agent's session. A **Daemon** that restores its **Terminals** after its own restart does not relaunch them in this sense.
_Avoid_: restart

**Startup Parameter**:
Text the user adds to an agent's command line, written as the parameter itself (`--model opus`). Startup Parameters and the skip-permissions flag belong to the agent session and are kept with it on its **Host**: every start of that session uses them.
_Avoid_: flag, option, argument (for the user-facing concept)

**Terminal View**:
The raw rendering of a **Terminal**'s screen.

**Chat View**:
The rendering of an agent **Terminal** as the conversation read from the agent's session. The **Desktop** labels it Conversation. A reply that the agent cannot take yet waits in the **Daemon**'s queue and is typed once the agent shows its input box, never into a question or a menu.
_Avoid_: transcript view

**Artifact**:
An interactive HTML page that an agent makes to present something to the user, opened from any **Desktop** or **Mobile** of the **Ring**. It is never shared outside the **Ring**. The user can send choices made in it back to the agent as a message; the page never sends by itself.
_Avoid_: report, preview, attachment, file link (which opens a file that already exists)

**Inbox**:
The view of all agent **Terminals** that puts those that need you first.
_Avoid_: dashboard, feed

**Link**:
A right of one agent **Terminal** over one other, on any **Host** of the **Ring**: send it a message, read its conversation and **Agent Status**, wait for it, compact it and start its new session. It is one-way. **Answer prompts** is an addition to one Link that also lets the holder answer the target's **Permission Prompts**.
_Avoid_: channel, connection, pairing, subscription

**Control**:
A right of one agent **Terminal** to act as the user does at a **Desktop**: see and manage every **Terminal** of the **Ring**, give and remove **Links**, administer the **Ring**. Only a person gives it.
_Avoid_: admin, root, supervisor

**Peer**:
The role one **Daemon** has at another when it carries a request for one of its own **Terminals**. It can do only what that **Terminal**'s rights, as the receiving **Daemon** holds them, allow.
_Avoid_: daemon link, bridge

### Relay and pairing

**Relay**:
An untrusted router that joins end-to-end encrypted streams between the devices of one **Ring** and never sees plaintext. Anyone can host one.
_Avoid_: server, proxy

**Hosted Relay**:
The **Relay** that the Ottiri project runs.

**Ring**:
The set of devices whose keys were paired with each other. It is what "one user" means to Ottiri.
_Avoid_: account, team

**Roster**:
The signed, versioned list of a **Ring**'s device keys and roles. The latest version is the **Ring**'s membership.
_Avoid_: member list, device list

**Computer Device**:
A computer's **Desktop** and its **Daemon** as one unit of **Ring** membership.

**Pairing**:
Adding a device's key to an existing **Ring** with approval from an enrolled device.

**Device Code**:
Eight random words from a fixed list of 4,096 that a computer without a **Ring** shows. Typing them on a device of a **Ring** adds the computer. A phone scans a QR code from a **Desktop** instead.

**Push Gateway**:
The service that wakes a **Mobile** through APNs or FCM. It carries only sealed payloads it cannot read, and it decides which **Rings** may use the **Hosted Relay**.
_Avoid_: notification server, push relay

**Subscription**:
A store purchase (Push or Hosted tier) made on a **Mobile**. The **Push Gateway** verifies them, but the app sells none yet.
_Avoid_: account, license, plan

**Grant**:
Access without a purchase, with a tier and an end, or for life. A **phone grant** covers one **Mobile**, a **Ring grant** covers one **Ring**.
_Avoid_: voucher, promo code

**Access Code**:
A code that gives its **Grant** to the first **Ring** that enters it. See [ACCESS.md](../services/push/ACCESS.md).

### Projects

**Project**:
A piece of work that a person wants to see together, on any number of **Hosts**. It has a name and can contain several repositories and folders, or none. Every repository starts as a **Project** of its own; a person can join several into one.
_Avoid_: repo, workspace, folder (each can be a part of a Project)

**Project Folder**:
The working directory of a **Terminal** on one **Host**, identified by the pair (Host, path). It suggests the **Project** of a new **Terminal**; whoever starts it, a person or an agent with **Control**, can choose another or none. No agent can move its own **Terminal** to another **Project**. **Terminals** in the same folder can belong to different **Projects**. A folder outside any repository suggests none, unless a person added it to a **Project**; a **Terminal** without a **Project** is listed under "No project".
_Avoid_: project (for the directory)

**Team**:
The agent **Terminals** of one **Project** while a person lets its agents communicate. Each may message, read and wait for every other one, on all **Hosts**, without a **Link** (ADR-0019). The switch is off until a person turns it on.
_Avoid_: group, Ring (that is the devices)

**Role**:
What an agent is there for, such as Reviewer: a name and a description that the agent reads itself and its **Team** finds it by. A person gives it, or an agent with **Control**, never to itself. It gives no right and limits none, except the **Project Manager**'s. All **Projects** share one list of them.
_Avoid_: agent type, persona

**Project Manager**:
The one agent **Terminal** that runs a **Project** together with the user. Only a person names it. While the agents of the **Project** may communicate, it may start **Terminals** there and close those that it started, on all **Hosts**, and it is told in place of the user when they finish. It answers their **Permission Prompts** only while a second switch of the **Project** is on (ADR-0020).
_Avoid_: lead, orchestrator, supervisor

## Relationships

### Terminals

- A **Host**'s **Terminals** are the source of truth. Every connected **Desktop** shows the same ones. Ending a **Terminal** ends it for everyone; closing a window or losing the connection ends nothing.
- Several devices may show the same **Terminal** at once, and all may type into it. Its size follows the one a person used last. A **Mobile** claims the size only when it types into the **Terminal View**.
- A **Daemon** that restarts launches its **Terminals** again and resumes each agent's session. A shell starts fresh.
- A **Host** runs an agent session in at most one live **Terminal**.
- A link that a program opens through `$BROWSER` opens on the **Desktop** where that **Terminal** is **Attended**, never on the **Host** itself and never on a **Mobile**. Only http and https links open.

### The Ring

- Every device reaches the others through the **Ring**'s **Relay**. A **Daemon** dials out only to that **Relay**. It opens no port.
- The **Relay** routes only between keys of the same **Ring** and enforces the newest **Roster**. It cannot grant membership: every device checks the signatures itself and refuses older versions.
- A **Ring** has exactly one **Relay**, named in its **Roster**. To use another one, devices leave and pair into a new **Ring**.
- A machine can be adopted only while it shows its **Device Code**, for at most 10 minutes. The code works once. Input ignores capitalization and accepts spaces or hyphens between words.
- Computer **Desktops** add and remove devices. A **Mobile** may too, after a fresh biometric confirmation. A **Daemon** can only remove itself.
- A machine that is in a **Ring** must leave it before it joins another. **Rings** are never merged.
- Removing a **Computer Device** removes its **Desktop** and its **Daemon** together. Their connections end at once, and local **Terminals** keep running. A removed device can only come back by **Pairing** again.
- Membership never ends by itself. A machine that was off for weeks comes back.

### Mobile

- A **Mobile** opens, reads, types into, answers, relaunches and ends agent **Terminals**. It gets no shells, no file browser and no git. The **Daemon** enforces this from the role in the **Roster**.
- Changing skip-permissions or **Startup Parameters**, and giving rights to an agent, needs a fresh biometric confirmation on the phone.
- A **Daemon** streams raw output to a **Mobile** only while the **Terminal View** is on screen: at most 1 frame per second, and 10 per second for 3 seconds after input.
- A **Mobile** is woken when an agent needs you, finishes or asks for access, each switchable. The **Daemon** decides and seals the payload to a key that serves only for pushes.
- No push is sent while a **Mobile** of the **Ring** is in the foreground, nor for a **Terminal** that is **Attended**. A push held back is never sent later.

### Agents acting for the user

- An agent reaches Ottiri through its own **Host**'s **Daemon**, normally as the MCP server `ottiri` that the **Daemon** adds to its launch. A **Terminal** has no rights until a person gives it a **Link** or **Control** (ADR-0012). It may ask for one, which shows as needs you.
- A message to another **Terminal** is typed as soon as that one shows its input box, headed by the sender's name and **Host**. The answer is not delivered back: the sender waits and reads it.
- A **Daemon** believes that a **Terminal** on another **Host** holds **Control** only when a person says so, never a **Peer**.

### Artifacts

- An **Artifact** lives only on the **Host** of the **Terminal** that made it. The **Daemon** keeps its own copy from the moment it is published, so it does not depend on the agent's files. Other devices fetch it when it is opened and keep no copy: while its **Host** is offline, it cannot be opened.
- An **Artifact** belongs to the agent session that made it and is listed beside that session. Resuming the session shows its **Artifacts** again. A changed **Artifact** keeps its link, and only the newest version is kept.
- A new or changed **Artifact** is announced in its session, with a button that opens it, until the user opens or dismisses that version on any device. The announcement comes from the **Host**, so it does not depend on what the agent writes.
- The link of an **Artifact** is `https://ottiri.com/artifact/<id>`. Ottiri opens it from the **Host** and never asks that website, which only tells a browser to use Ottiri. A link that an agent copied wrong still opens the **Artifact** of the session whose id it has.
- An **Artifact** that nobody opened or changed for 30 days is deleted.
- An **Artifact** may load libraries, fonts and pictures from the web. Without internet those parts are missing. It cannot reach Ottiri, the user's files or another **Artifact**.

### Versions

- Devices of different versions keep working together. A feature one side lacks is not offered, or answers with a message (ADR-0014).
- A **Desktop** can update any **Host** of its **Ring**. Ottiri never updates itself without being asked, and nothing is downgraded.
- A **Host** keeps its agents at their newest version, in the way each was installed or with the commands a user set, unless a user switched that off (ADR-0017). Open sessions keep the version they started with.
- A **Mobile** never updates, installs or starts a **Daemon**.

## Easily confused

- "User" in "all of a user's devices" means a **Ring**, not an account: there are no accounts, only paired keys.
- "Agent" means an AI CLI (Claude Code, Codex, …). The background process on a **Host** is the **Daemon**, never "agent".
