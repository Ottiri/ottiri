# ottiri-client

A blocking Rust client for the local socket of a running Host, on Linux. The window and the `ottiri` commands use it. It never starts a Host, reconnects or sends a request twice.

The API is documented in [`src/lib.rs`](src/lib.rs). In short:

- `Client::connect(socket, expected_pid)` connects. It checks that the process at the other end has your user ID and exactly that process ID before it sends anything. The caller finds the socket and the process ID.
- `Client::list`, `open_shell` and `close` list, open and end sessions.
- `Client::attach(id)` turns the connection into a `Reader` and a `Writer` for one session.

## Rules

- **Order.** The first event of a `Reader` is the size of the terminal. Then follow the replay and the live output as one stream, without a gap or a marker between them. The end of an event is not the end of an escape sequence or a UTF-8 character.
- **Request IDs.** The caller gives each `input`, `resize` and `reply` an ID from 1 up. The Host answers with `Ack` or `Rejected` and the same ID. Do not use an ID again before its answer.
- **Uncertain requests.** A successful call means that the request was written to the socket, not that the Host accepted it. When the connection fails before the answer, the outcome is unknown. Do not send the input again by yourself.
- **Time limit.** Each operation has 10 seconds in total. After a timeout the outcome is unknown as well.
- **End.** After `Ended` there is no more output, but answers to earlier requests can still arrive. `Writer::shutdown` detaches and wakes a blocked reader. It does not end the session.
- **Limits.** A terminal has at most 1,000,000 cells, a frame at most 64 MiB.

## Tests

The integration test runs a real Host with a temporary home. It needs [libghostty-vt](../../../tools/terminal-state/README.md). From the repository root:

```sh
cargo build --locked -p ottiri-host --bin ottirid
OTTIRI_TEST_DAEMON="$PWD/target/debug/ottirid" \
  cargo test --locked --manifest-path apps/desktop/client/Cargo.toml
```
