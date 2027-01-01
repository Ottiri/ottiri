# Adding an agent

Every command line agent already runs in a session of Ottiri, as in any terminal. This page says what an agent needs to get a **Conversation** as well: on the computer and on the phone, and for the other agents that send it work. Add it in parts. Reading alone is useful, and then the window and the phone offer only that.

## Reading

An agent can be added when it keeps each session in a file of JSON lines that only grows.

1. Write `crates/core/src/chat/<agent>.rs` with an implementation of `Conversation`. The trait is in [`agents.rs`](../crates/core/src/chat/agents.rs), and [`pi.rs`](../crates/core/src/chat/pi.rs) is the shortest example. It says where the sessions are, which file belongs to a session, and what each line shows.
2. Add the agent to `ChatAgent` in `agents.rs`, and to its list `ALL`. Without the second it compiles and has no Conversation.
3. Teach `crates/core/src/launch.rs` the program's name, if it does not know it, and how to resume a session. The function `first_words` there lists the agents that can be opened with a first message.
4. For a new chat on the phone and its list of past sessions, add the agent to `crates/host/src/server/role.rs`, `crates/core/src/past.rs` and `apps/mobile/crates/ffi/src/newchat.rs`.

The limits on reading, pages, branches and the check that a file is in the agent's own folder are the same for all agents. Your code gets one line at a time. Return nothing for a line that you do not know: a newer version of the agent will write some.

The window and the phone need no change. The Host tells them for each session what its Conversation can do (`TerminalInfo::conversation`).

## Which session it is, and what it is doing

Ottiri has to learn the id of the session, and when a turn begins and ends. Most agents run a command on such events, called a hook. Ottiri adds its own when it starts the agent: see `HookAgent` in `crates/core` and how it is used. Without this there is no Conversation, because nobody knows which file to read.

## Replying

`Conversation::takes` says how a message gets to the agent.

- **`Takes::Inbox`**: an extension inside the agent asks Ottiri for messages. Choose this when the agent has extensions. Nothing depends on what the screen looks like. The extension runs `ottirid inbox --socket PATH --acts`, which the head of [`inbox.rs`](../crates/host/src/inbox.rs) describes, and [`pi_status.js`](../crates/core/src/pi_status.js) is a complete example with pictures, commands and stopping. The Host's side is [`server/inbox.rs`](../crates/host/src/server/inbox.rs): its list of commands that need the screen, and its own `/compact` and `/new`, are those of Pi.
- **`Takes::Typed`**: Ottiri types into the agent's terminal. It must then know the agent's empty input box, a box with text in it, and every question the agent asks, or it would type into the wrong place. That is `crates/core/src/prompt.rs`, with recorded screens as tests.

## Testing

- Real lines of the agent, with private text replaced, go into the tests of `chat.rs`: a message, a tool call with its result, an interrupted turn, and a branch if the agent has them.
- `apps/desktop/tests/status.py` and `conversation.py` run the real agents against a model on this computer. Add yours there. Check a resumed session, a restarted Host and a new session inside the agent.
- The tests of the other agents must pass unchanged.
