# The user hears once when what they asked for is over

The user asks a session for something. It gives work to others, they write back and forth, and every
turn in between ends. Until now each of these ends was a notification, or none was, when a project
manager heard it instead (ADR-0020). Nobody said when the whole was over. So the **Host** of the
session that the user asked follows the work and tells them once, when it is over.

**What is followed.** A turn that read a message of the user is a **Request**. Each message that
Ottiri delivers for an agent is a **Letter**, also the first message of a new session and Ottiri's own
notes. A letter belongs to what its turn had read before it was sent. The request is over when its turn
has ended and every letter that came out of it was read and dealt with. An unknown cause counts as the
user.

**What proves it.** Only the agent's own record shows that it has read a message: the transcript of
Claude Code, the list of messages that Codex reports, the extension in Pi. A message that comes in the
last moment of a turn is read in the next one, and waits until then.

**Nothing is lost silently.** The sender makes the id of a letter and writes it down before the letter
leaves. The receiver writes it down before it types. So a lost answer leaves a letter open, and an id
that a Host does not know never arrived. The letters of a session that crashed stay open. What cannot be
found out closes as *unchecked*, and the user is told so. Ottiri never says that the work succeeded: it
says that it is over, or passes on the agent's words.

**Across Hosts.** The Host of the request asks the others what became of its letters, in one call for
each. They only answer. Nothing is pushed back, so nothing has to be repeated or confirmed. A
**Receipt** has no text of a conversation.

**A letter that comes back.** One that waited for a free input and is not typed after all is told to its
sender by the Host of the sender, once, with the reason, unless the sender found that out itself. That
note is no letter of anybody, so nothing is told of it. The request goes on with it: what the sender does
then belongs to it.

**What the user hears.** What only they can do, at once. The end, once. A stop of the session that they
asked, at once. Without sound, and at most once for each request: that there is no news, or that it is
still going. Everything between agents: nothing. An agent can say in its own words what it needs from the user, or
that the work is done. It has no other way to notify them.

**Seen on one device, gone on all.** Each of these is a **Notice** with an id of its own. The Host keeps
it and lists it with the session. A device that showed it to the user says so, and the others take it
away. That a notification was delivered or swiped away does not count. Seen takes away the
notification, never the question: it stays marked until it is answered. A locked phone learns it with a
push, as far as its system allows one that shows nothing.

## Considered Options

- **Tell each end that the user caused, and no other.** Rejected: the user would hear that the project
  manager has given the work away, and not when it is done.
- **Nobody in the Project has worked for some seconds.** Rejected: two requests keep each other open,
  and a build or a slow answer has no longest time.
- **An id of the request that travels with each message.** Rejected: it needs the same knowledge of what
  a turn has read, and one older Host on the way breaks the chain.
- **Hosts report back what became of a letter.** Rejected: a report can get lost, so it needs its own
  confirmation and repetition. A question that is asked again needs neither.
- **The agent alone says when it is done.** Rejected: one that forgets it leaves the user waiting.
- **The device decides.** Rejected: nothing would happen while none is connected, and two would not agree.

## Consequences

- It depends on what three programs write about themselves. When one changes that, Ottiri notifies too
  often, as before, and not too seldom.
- An older Host does not answer for letters. Its end of the turn counts, and what it passed on is not
  followed.
- Older Desktops and phones hear less than before, because the Host still says which ends are not for
  the user. They do not show an agent's own words.
- Work that one agent gives another outside Ottiri is not followed.
