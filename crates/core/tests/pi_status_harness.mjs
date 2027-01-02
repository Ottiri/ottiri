// Drives the owned Pi extension (`pi_status.js`, copied beside a fake Pi package) with a fake
// `pi` and checks what it reports and appends. Run by `pi_status_js.rs`:
// node pi_status_harness.mjs <dir with pi_status.js> <argv log> <fake event exe> [real Pi package]
// Run with the working directory <dir>: the directory "Pi" started in.
import assert from "node:assert/strict";
import { mkdirSync, readFileSync, writeFileSync, existsSync, realpathSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const [dir, log, exe, piPkg] = process.argv.slice(2);
const cwd = realpathSync(process.cwd());
const ext = (await import(pathToFileURL(join(dir, "pi_status.js")).href)).default;
const project = join(dir, "sessions", "--proj--");
const other = join(dir, "sessions", "--other--");
mkdirSync(project, { recursive: true });
mkdirSync(other, { recursive: true });

function fakePi() {
  const handlers = {}, appended = [], servers = {}, said = [], own = {};
  return {
    handlers, appended, servers, said, own,
    registerCommand(name, options) { own[name] = options; },
    getCommands: () => [
      { name: "tidy", description: "Tidies\nup", source: "prompt" },
      { name: "mine", source: "extension" },
      ...Object.keys(own).map(name => ({ name, source: "extension" })),
    ],
    registerMcpServer(name, config) { servers[name] = config; },
    sendUserMessage(text, options) { said.push([text, options]); },
    on(name, fn) { handlers[name] = fn; },
    appendEntry(type, data) { appended.push([type, data]); },
  };
}
function ctx(sm) {
  return { isIdle: () => true, ui: { notify() {} }, sessionManager: sm };
}
function sm(over = {}) {
  return {
    getSessionId: () => "S1",
    getSessionDir: () => project,
    getSessionFile: () => join(project, "a_S1.jsonl"),
    getEntries: () => [{ id: "e1" }, { id: "e2" }],
    getLeafId: () => "e2",
    ...over,
  };
}
const reports = () => existsSync(log) ? readFileSync(log, "utf8").trim().split("\n").filter(Boolean) : [];
const clear = () => writeFileSync(log, "");

// Without the event executable nothing is registered.
delete process.env.OTTIRI_EVENT_EXE;
// The tests can run inside a Terminal of Ottiri.
delete process.env.OTTIRI_TERMINAL_KEY;
const none = fakePi();
ext(none);
assert.deepEqual(Object.keys(none.handlers), []);

process.env.OTTIRI_EVENT_EXE = exe;
process.env.OTTIRI_EVENT_SOCKET = join(dir, "sock");
process.env.OTTIRI_TERMINAL_ID = "00000000-0000-0000-0000-000000000001.1";

// Every reason sends the session, a growing sequence and the reason with the status.
let pi = fakePi();
ext(pi);
let seq = 0;
const inc = globalThis[Symbol.for("ottiri.pi-status")].incarnation;
assert.match(inc, /^[0-9a-f-]{36}$/);
for (const reason of ["startup", "reload", "new", "resume", "fork"]) {
  if (reason === "reload") { pi = fakePi(); ext(pi); } // /reload loads the module again
  clear();
  const id = `01a24af8-${reason}`;
  await pi.handlers.session_start({ type: "session_start", reason }, ctx(sm({ getSessionId: () => id })));
  seq += 1;
  assert.deepEqual(reports(), [`event --strict --session ${id} --incarnation ${inc} --seq ${seq} --reason ${reason} - finished`], reason);
}
// A later report of the same session carries the same session and sequence.
clear();
await pi.handlers.agent_start();
await new Promise(r => setTimeout(r, 50));
assert.deepEqual(reports(), [`event --strict --session 01a24af8-fork --incarnation ${inc} --seq ${seq} --reason fork - working`]);
await pi.handlers.agent_settled();
pi.handlers.session_shutdown();

// What else Ottiri asks for: each once, confirmed only when Pi has it.
{
  const box = join(dir, "acts-inbox"), offer = join(dir, "offer"), got = join(dir, "acts-confirmed");
  const picture = join(dir, "a.png"), note = join(dir, "b.txt");
  writeFileSync(picture, "png"); writeFileSync(note, "text");
  const asks = [
    { reply: "stop", text: "", act: "stop" },
    { reply: "compact", text: "keep the plan", act: "compact" },
    { reply: "short", text: "", act: "compact" },
    { reply: "new", text: "", act: "new-session" },
    { reply: "later", text: "", act: "not-known-yet" },
    { reply: "picture", text: "look", files: [picture, note] },
    { reply: "mine", text: "/mine now", command: true },
    { reply: "tidy", text: "/tidy src", command: true },
  ];
  writeFileSync(box, `#!/bin/sh
[ "$1" = inbox ] || exit 0
read line; echo "$line" > '${offer}'
${asks.map(it => `echo '${JSON.stringify(it)}'`).join("\n")}
while read one; do echo "$one" >> '${got}'; done
`, { mode: 0o755 });
  writeFileSync(got, "");
  process.env.OTTIRI_EVENT_EXE = box;
  process.env.OTTIRI_TERMINAL_KEY = "k";
  const p = fakePi(), calls = [];
  ext(p);
  await p.handlers.session_start({ reason: "startup" }, {
    ...ctx(sm()), abort: () => calls.push("abort"), compact: it => {
      calls.push(it.customInstructions);
      if (it.customInstructions) void p.handlers.session_before_compact({});
      else it.onError(new Error("Nothing to compact"));
    },
  });
  const until = async done => { for (let n = 0; n < 200 && !done(); n++) await new Promise(r => setTimeout(r, 20)); };
  const confirmed = () => readFileSync(got, "utf8").trim().split("\n");
  await until(() => p.said.length === 4 && confirmed().length === 4);
  assert.deepEqual(JSON.parse(readFileSync(offer, "utf8")), [
    { name: "tidy", text: "/tidy", about: "Tidies", in_terminal: false },
    { name: "mine", text: "/mine", about: "", in_terminal: true },
  ]);
  assert.deepEqual(calls, ["abort", "keep the plan", undefined]);
  const looked = `look\n${note}`;
  assert.deepEqual(p.said, [
    ["/ottiri-new", { expandPromptTemplates: true }],
    [[{ type: "text", text: looked }, { type: "image", data: "cG5n", mimeType: "image/png" }], { expandPromptTemplates: false }],
    ["/mine now", { expandPromptTemplates: true }],
    ["/tidy src", { expandPromptTemplates: true }],
  ]);
  assert.deepEqual(confirmed(), ["stop", "compact", "!short", "mine"]);
  let started = 0;
  await p.own["ottiri-new"].handler("", { newSession: async () => { started++; } });
  assert.equal(started, 1);
  void p.handlers.before_agent_start({ prompt: looked });
  p.handlers.input({ text: "/tidy src", source: "extension" });
  void p.handlers.before_agent_start({ prompt: "the whole template" });
  await until(() => confirmed().length === 6);
  assert.deepEqual(confirmed().slice(4), ["picture", "tidy"]);
  p.handlers.session_shutdown();
  process.env.OTTIRI_EVENT_EXE = exe;
  delete process.env.OTTIRI_TERMINAL_KEY;
  pi = fakePi(); ext(pi);
  clear();
}

// The Ottiri tools, and a message from the user: given to Pi as plain text, then confirmed.
assert.deepEqual(pi.servers.ottiri.args, ["mcp", "--terminal-only", "--socket", join(dir, "sock")]);
assert.equal(pi.servers.ottiri.env.OTTIRI_TERMINAL_ID, process.env.OTTIRI_TERMINAL_ID);
{
  const box = join(dir, "fake-inbox"), got = join(dir, "confirmed");
  writeFileSync(box, `#!/bin/sh
[ "$1" = inbox ] || exit 0
read offer
echo '{"reply":"r1","text":"/quit is text"}'
read a; echo "$a" > '${got}'
read b
`, { mode: 0o755 });
  process.env.OTTIRI_EVENT_EXE = box;
  process.env.OTTIRI_TERMINAL_KEY = "k";
  for (const [idle, options, next] of [[true, { expandPromptTemplates: false }, "before_agent_start"],
    // Pi makes room first, and only then begins with the message it accepted.
    [true, { expandPromptTemplates: false }, "session_before_compact"], [false, { expandPromptTemplates: false, deliverAs: "steer" }]]) {
    const p = fakePi(); ext(p);
    writeFileSync(got, "");
    await p.handlers.session_start({ reason: "startup" }, { ...ctx(sm()), isIdle: () => idle });
    for (let n = 0; n < 200 && !p.said.length; n++) await new Promise(r => setTimeout(r, 20));
    // Taken without a word is not received: Pi says so itself.
    await new Promise(r => setTimeout(r, 100));
    assert.equal(readFileSync(got, "utf8"), "");
    const text = "/quit is text";
    p.handlers.input({ text, source: "extension", streamingBehavior: idle ? undefined : "steer" });
    if (idle) {
      await new Promise(r => setTimeout(r, 100));
      assert.equal(readFileSync(got, "utf8"), "");
      void p.handlers[next]({ prompt: text });
    }
    for (let n = 0; n < 200 && !readFileSync(got, "utf8"); n++) await new Promise(r => setTimeout(r, 20));
    assert.deepEqual(p.said, [["/quit is text", options]]);
    assert.equal(readFileSync(got, "utf8"), "r1\n");
    p.handlers.session_shutdown();
  }
  delete process.env.OTTIRI_TERMINAL_KEY;
  process.env.OTTIRI_EVENT_EXE = exe;
}

// What a turn has read, and how it broke off: the message that began it with "working", and every
// one that its model got with the end, which a message does not change that came before the turn.
{
  const told = join(dir, "told"), tell = join(dir, "fake-tell");
  writeFileSync(tell, `#!/bin/sh\ncase "$*" in *--turn*) cat;; *) printf null;; esac >> '${told}'; echo >> '${told}'\n`, { mode: 0o755 });
  process.env.OTTIRI_EVENT_EXE = tell;
  for (const [end, settled, broke] of [
    [[{ role: "assistant", stopReason: "stop" }], { aborted: false }, {}],
    [[{ role: "assistant", stopReason: "error" }], { aborted: false }, { broke: "failed" }],
    [[{ role: "assistant", stopReason: "aborted" }], { aborted: true }, { broke: "aborted" }],
  ]) {
    const p = fakePi(); ext(p); writeFileSync(told, "");
    await p.handlers.session_start({ reason: "startup" }, { ...ctx(sm()), isIdle: () => false });
    await p.handlers.agent_settled({ aborted: false });
    await p.handlers.before_agent_start({ prompt: "one" });
    await p.handlers.agent_start({});
    p.handlers.message_start({ message: { role: "user", content: "one" } });
    p.handlers.message_start({ message: { role: "assistant", content: [] } });
    p.handlers.message_start({ message: { role: "user", content: [{ type: "text", text: "two" }, { type: "image" }] } });
    p.handlers.agent_end({ messages: end });
    await p.handlers.agent_settled(settled);
    assert.deepEqual(readFileSync(told, "utf8").trim().split("\n").map(line => JSON.parse(line)),
      [null, null, { message: "one" }, { read: ["one", "two"], ...broke }]);
    p.handlers.session_shutdown();
  }
  process.env.OTTIRI_EVENT_EXE = exe;
}

// A dialog of an extension waits for the user; then Pi is what it was before. It says nothing of a
// turn, loses nothing of one, and one that is over at once may say nothing at all.
{
  const told = join(dir, "asked"), tell = join(dir, "fake-asks");
  writeFileSync(tell, `#!/bin/sh\nfor last; do :; done\ncase "$*" in *--turn*) t=$(cat);; *) t=null;; esac\nsleep 0.05\necho "$last $t" >> '${told}'\n`, { mode: 0o755 });
  process.env.OTTIRI_EVENT_EXE = tell;
  const said = () => readFileSync(told, "utf8").trim().split("\n");
  const p = fakePi(); ext(p); writeFileSync(told, "");
  const asks = on => p.handlers[on ? "ui_prompt_start" : "ui_prompt_end"]({ kind: "confirm" });
  await p.handlers.session_start({ reason: "startup" }, { ...ctx(sm()), isIdle: () => true });
  await asks(true);
  await asks(false);
  assert.deepEqual(said(), ["finished null", "needs-you null", "finished null"]);
  writeFileSync(told, "");
  void p.handlers.before_agent_start({ prompt: "one" });
  await asks(true);
  await asks(false);
  p.handlers.message_start({ message: { role: "user", content: "one" } });
  await asks(true);
  void p.handlers.agent_settled({ aborted: true });
  await asks(false);
  for (let n = 0; n < 100 && said().length < 5; n++) await new Promise(r => setTimeout(r, 20));
  assert.deepEqual(said(), ['working {"message":"one"}', "needs-you null", "working null", "needs-you null",
    'finished {"read":["one"],"broke":"aborted"}']);
  p.handlers.session_shutdown();
  process.env.OTTIRI_EVENT_EXE = exe;
}

// An invalid id sends no session; an unknown reason no reason.
for (const bad of ["--x", "../a", "a".repeat(201), 7, undefined]) {
  pi = fakePi(); ext(pi); clear();
  await pi.handlers.session_start({ reason: "startup" }, ctx(sm({ getSessionId: () => bad })));
  assert.deepEqual(reports(), ["event --strict - finished"], String(bad));
  pi.handlers.session_shutdown();
}
pi = fakePi(); ext(pi); clear();
await pi.handlers.session_start({ reason: "bogus" }, ctx(sm()));
assert.match(reports()[0], /^event --strict --session S1 --incarnation [0-9a-f-]+ --seq \d+ - finished$/);

// session_tree: the leaf is written only when it is not the file's last entry.
const tree = (over) => { pi.appended.length = 0; pi.handlers.session_tree({ type: "session_tree" }, ctx(sm(over))); return pi.appended.slice(); };
const head = (c) => JSON.stringify({ type: "session", version: 3, id: "S1", cwd: c }) + "\n";
writeFileSync(join(project, "a_S1.jsonl"), "\n" + head(cwd));
assert.deepEqual(tree({ getLeafId: () => "e1" }), [["ottiri.leaf", {}]]);
assert.deepEqual(tree({ getLeafId: () => "e2" }), []);
assert.deepEqual(tree({ getLeafId: () => null }), [["ottiri.leaf", {}]]);
assert.deepEqual(tree({ getLeafId: () => null, getEntries: () => [] }), []);
assert.deepEqual(tree({ getLeafId: () => "e1", getEntries: () => { throw new Error("x"); } }), []);
// Not persisted yet (no file), or a session of another Project's storage: nothing.
assert.deepEqual(tree({ getLeafId: () => "e1", getSessionFile: () => join(project, "missing.jsonl") }), []);
assert.deepEqual(tree({ getLeafId: () => "e1", getSessionFile: () => undefined }), []);
writeFileSync(join(other, "b_S9.jsonl"), head(cwd));
assert.deepEqual(tree({ getLeafId: () => "e1", getSessionFile: () => join(other, "b_S9.jsonl"), getSessionDir: () => other }), []);
// In the right directory, but its header names another working directory (a resumed
// session of another Project whose directory name encodes alike, like /a-b and /a/b).
writeFileSync(join(project, "c_S2.jsonl"), head(join(cwd, "elsewhere")));
assert.deepEqual(tree({ getLeafId: () => "e1", getSessionFile: () => join(project, "c_S2.jsonl") }), []);
// No header at all.
writeFileSync(join(project, "d_S3.jsonl"), "not json\n");
assert.deepEqual(tree({ getLeafId: () => "e1", getSessionFile: () => join(project, "d_S3.jsonl") }), []);
// Two Pi processes on one real session file (Pi's own SessionManager): each moves to
// another branch and writes its leaf; reloading the file takes the last writer's branch.
if (piPkg) {
  const { SessionManager } = await import(pathToFileURL(join(piPkg, "dist/index.js")).href);
  const a = SessionManager.create(cwd, project, { id: "TWO" });
  const u1 = a.appendMessage({ role: "user", content: "u1", timestamp: Date.now() });
  const u2 = a.appendMessage({ role: "user", content: "u2", timestamp: Date.now() });
  a.appendMessage({ role: "user", content: "u3", timestamp: Date.now() });
  const file = a.getSessionFile();
  const one = SessionManager.open(file, project), two = SessionManager.open(file, project);
  const writer = (sm) => {
    const p = { on() {}, appendEntry: (t, d) => sm.appendCustomEntry(t, d) };
    const h = {}; p.on = (n, f) => { h[n] = f; };
    ext(p);
    return () => h.session_tree({}, ctx(sm));
  };
  const moveOne = writer(one), moveTwo = writer(two);
  one.branch(u1); moveOne();
  two.branch(u2); moveTwo();
  const reloaded = SessionManager.open(file, project);
  const leaf = reloaded.getEntry(reloaded.getLeafId());
  assert.equal(leaf.type, "custom");
  assert.equal(leaf.customType, "ottiri.leaf");
  assert.equal(leaf.parentId, u2, "the last writer's branch");
  const texts = reloaded.getBranch().filter(e => e.type === "message").map(e => e.message.content);
  assert.deepEqual(texts, ["u1", "u2"]);
  console.log("pi_status harness: two writers on a real Pi file: last writer decides");
} else {
  console.log("pi_status harness: no Pi package: two-writer case not exercised");
}
console.log("pi_status harness: ok");
