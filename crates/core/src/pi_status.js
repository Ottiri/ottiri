// Per-launch Pi 1.4+ lifecycle and session reporting, the Ottiri tools and the messages
// from Ottiri. No output or provider data is read: only session and entry ids, the session file's
// header, and the messages that a turn has read. Those go to the Host on this computer, which
// compares them with the ones it delivered and keeps none. Every report
// names the session Pi is in, why Pi entered it, a random id of this Pi process and a
// number that only grows within it (kept on globalThis, so a /reload, which loads this
// module again, continues them). After a move in the session tree it appends one empty
// custom entry (`ottiri.leaf`) so that Pi loads the branch on screen next time: Pi takes
// the file's last entry as the leaf. Only for a session whose file really lies in the
// session directory Pi started with and whose header names the directory Pi started in;
// when two Pi processes share one file, the last one to write decides which branch both
// load next. That includes a transcript another Terminal runs that the user resumed inside
// Pi: the Daemon refuses the link, the leaf is still written (the documented two-writer
// behaviour).
import { VERSION } from "@earendil-works/pi-coding-agent";
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import { closeSync, openSync, readFileSync, readSync, realpathSync, statSync } from "node:fs";
import { dirname, extname } from "node:path";

export default function (pi) {
  const version = typeof VERSION === "string" && /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(VERSION);
  if (!version || version[1] !== "1" || Number(version[2]) < 4) return;
  const env = { ...process.env };
  const exe = env.OTTIRI_EVENT_EXE;
  if (!exe || !env.OTTIRI_EVENT_SOCKET || !env.OTTIRI_TERMINAL_ID) return;
  let session;
  const real = p => { try { return realpathSync(p); } catch { return undefined; } };
  const shared = globalThis[Symbol.for("ottiri.pi-status")] ??= {
    seq: 0, dir: undefined, cwd: real(process.cwd()), incarnation: randomUUID(),
  };
  const REASONS = ["startup", "reload", "new", "resume", "fork"];
  const validId = id => typeof id === "string" && /^[A-Za-z0-9][A-Za-z0-9_-]{0,199}$/.test(id) ? id : undefined;

  // The Ottiri tools, as Claude Code and Codex get them. A server named `ottiri` in the user's
  // own mcp.json wins.
  try {
    pi.registerMcpServer?.("ottiri", {
      command: exe,
      args: ["mcp", "--terminal-only", "--socket", env.OTTIRI_EVENT_SOCKET],
      env: { OTTIRI_TERMINAL_ID: env.OTTIRI_TERMINAL_ID, OTTIRI_TERMINAL_KEY: env.OTTIRI_TERMINAL_KEY ?? "" },
      description: "Ottiri: show the user a page (Artifact), and work with other sessions",
      exposure: "direct",
    });
  } catch { /* a Pi without it goes on as before */ }

  // The messages from Ottiri: `ottirid inbox` prints each as a line of JSON and gets its id
  // back once Pi has it.
  let inbox;
  // Only a command's handler may start a session.
  const NEW = "ottiri-new";
  try {
    pi.registerCommand?.(NEW, {
      description: "Start a new session (used by Ottiri)",
      handler: async (_args, ctx) => { await ctx.newSession(); },
    });
  } catch { /* a Pi without it goes on as before */ }
  function commands() {
    try {
      const line = text => (text ?? "").trim().split("\n")[0].slice(0, 200);
      return pi.getCommands().filter(it => it.name !== NEW).slice(0, 500)
        // What an extension's own command does shows only on Pi's screen.
        .map(it => ({ name: it.name, text: `/${it.name}`, about: line(it.description), in_terminal: it.source === "extension" }));
    } catch { return []; }
  }
  const PICTURES = { ".png": "image/png", ".jpg": "image/jpeg", ".jpeg": "image/jpeg", ".gif": "image/gif", ".webp": "image/webp" };
  // What the models take. Pi reads a larger one from its path, smaller.
  const PICTURE_MAX = 3 * 1024 * 1024;
  function withFiles(text, files) {
    const pictures = [], paths = [];
    for (const path of files) {
      const mimeType = PICTURES[extname(path).toLowerCase()];
      try {
        if (!mimeType || statSync(path).size > PICTURE_MAX) throw undefined;
        pictures.push({ type: "image", data: readFileSync(path).toString("base64"), mimeType });
      } catch { paths.push(path); }
    }
    const all = [text, ...paths].filter(Boolean).join("\n") || "See the picture.";
    return [{ type: "text", text: all }, ...pictures];
  }
  // Handed to Pi and not yet seen there. Pi refuses some without a word to us (while it
  // compacts, without a login), so only its own events confirm one.
  let handed = [];
  function confirm(one) {
    handed = handed.filter(it => it !== one);
    if (inbox === one.child) one.child.stdin.write(`${one.reply}\n`);
  }
  function refuse(one) {
    handed = handed.filter(it => it !== one);
    if (inbox === one.child) one.child.stdin.write(`!${one.reply}\n`);
  }
  function has(text) {
    const one = handed.find(it => it.text === text);
    if (one) confirm(one);
  }
  function take(one, { text, files = [], command, act }, ctx) {
    if (act === "stop") { ctx.abort(); return confirm(one); }
    if (act === "compact") {
      one.compacts = true;
      handed = [...handed.slice(-20), one];
      ctx.compact({
        ...(text ? { customInstructions: text } : {}),
        onError: error => {
          // It began when it is not waiting any more.
          if (handed.includes(one)) refuse(one);
          try { ctx.ui.notify(String(error?.message ?? error), "error"); } catch { /* stale */ }
        },
      });
      return;
    }
    // Ottiri sees the new session.
    if (act === "new-session") return pi.sendUserMessage(`/${NEW}`, { expandPromptTemplates: true });
    if (act) return;
    const content = files.length ? withFiles(text, files) : text;
    one.text = files.length ? content[0].text : text;
    handed = [...handed.slice(-20), one];
    // Plain text unless Ottiri says that it is a command; while Pi works, its model reads it
    // at the next step.
    pi.sendUserMessage(content, {
      expandPromptTemplates: command === true, ...(ctx.isIdle() ? {} : { deliverAs: "steer" }),
    });
    if (!command) return;
    // An extension's own command runs at once and no event tells of it. The text of the
    // others changes on its way, which `input` sees before.
    const name = text.slice(1).split(/\s/)[0];
    if (pi.getCommands().some(it => it.name === name && it.source === "extension")) confirm(one);
    else one.expands = true;
  }
  function listen(s) {
    if (s.closed || inbox || !env.OTTIRI_TERMINAL_KEY || s.ctx.hasUI === false) return;
    let child, rest = "";
    try {
      child = spawn(exe, ["inbox", "--socket", env.OTTIRI_EVENT_SOCKET, "--acts"], {
        shell: false, env, stdio: ["pipe", "pipe", "ignore"], windowsHide: true,
      });
    } catch { return; }
    inbox = child;
    child.stdin.on("error", () => {});
    child.stdin.write(`${JSON.stringify(commands())}\n`);
    child.stdout.setEncoding("utf8");
    child.stdout.on("data", data => {
      const lines = (rest + data).split("\n");
      rest = lines.pop();
      for (const line of lines) {
        const now = session;
        if (inbox !== child || !now || now.closed) return;
        try {
          const message = JSON.parse(line);
          take({ reply: message.reply, child }, message, now.ctx);
        } catch { /* not confirmed: Ottiri says so */ }
      }
    });
    const ended = code => {
      if (inbox !== child) return;
      inbox = undefined;
      // 1 and 2: this Host has no inbox for it.
      if (code === 1 || code === 2) return;
      setTimeout(() => { if (session && !session.closed) listen(session); }, 5000).unref?.();
    };
    child.once("error", () => ended(1));
    child.once("exit", ended);
    // Pi may end while it runs.
    child.unref(); child.stdin.unref?.(); child.stdout.unref?.();
  }
  function silence() {
    const child = inbox;
    inbox = undefined;
    handed = [];
    child?.stdin.end();
    child?.kill();
  }

  function stop(s) {
    if (!s) return;
    s.closed = true;
    clearTimeout(s.idle);
    clearTimeout(s.retry);
    s.cancel?.();
    s.wait?.();
    s.wait = undefined;
  }

  // What the turn did (`TurnFacts`): with "working" the message that began it, with "finished"
  // those that it read and how it broke off, if it did. Only the newest: the Host takes no more.
  const MESSAGES = 20;
  function textOf(message) {
    const parts = typeof message.content === "string" ? [message.content]
      : (message.content ?? []).filter(part => part?.type === "text").map(part => part.text);
    return parts.join("\n");
  }
  function began(s, message) {
    s.read = [];
    s.failed = false;
    s.turn = typeof message === "string" ? { message } : undefined;
  }
  function ended(s, aborted) {
    const broke = aborted ? "aborted" : s.failed ? "failed" : undefined;
    s.turn = s.read && { read: s.read, ...(broke ? { broke } : {}) };
    s.read = undefined;
  }

  function attempt(s, status) {
    // An uncertain opposite-status send invalidates old acknowledgement knowledge.
    if (s.ack !== status) s.ack = undefined;
    return new Promise(resolve => {
      let child, timer, done = false;
      const finish = (ok, kill = false) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        if (kill) child?.kill("SIGKILL");
        child?.stdin?.destroy();
        child?.stdout?.destroy();
        child?.stderr?.destroy();
        s.cancel = undefined;
        resolve(ok);
      };
      s.cancel = () => finish(false, true);
      try {
        const report = s.sid
          ? ["--session", s.sid, "--incarnation", shared.incarnation, "--seq", String(s.seq), ...(s.reason ? ["--reason", s.reason] : [])]
          : [];
        const turn = s.turn;
        child = spawn(exe, ["event", "--strict", ...(turn ? ["--turn"] : []), ...report, "-", status], {
          shell: false, env, stdio: [turn ? "pipe" : "ignore", "ignore", "ignore"], windowsHide: true,
        });
        child.stdin?.on("error", () => {});
        child.stdin?.end(JSON.stringify(turn));
        child.once("error", () => finish(false));
        child.once("exit", code => finish(code === 0));
        timer = setTimeout(() => finish(false, true), 2500);
      } catch {
        finish(false);
      }
    });
  }

  function pump(s) {
    if (!s.running) s.sending = sends(s);
  }
  async function sends(s) {
    if (s.closed) return;
    s.running = true;
    try {
      while (!s.closed && s.pending) {
        const revision = s.revision, status = s.desired;
        s.pending = false;
        const ok = await attempt(s, status);
        if (s.closed) break;
        if (ok) s.ack = status;
        if (revision !== s.revision) continue;
        s.wait?.();
        s.wait = undefined;
        if (!ok) {
          if (s.tries++ === 0) {
            s.retry = setTimeout(() => {
              s.retry = undefined;
              if (s.closed || revision !== s.revision) return;
              s.pending = true;
              pump(s);
            }, 250);
          } else {
            try { s.ctx.ui.notify("ottiri: Pi status reporting unavailable", "warning"); } catch { /* stale/no UI */ }
          }
        }
      }
    } finally {
      s.running = false;
    }
  }

  function desire(s, status) {
    if (s.closed) return Promise.resolve();
    clearTimeout(s.retry);
    s.retry = undefined;
    // Repeated lifecycle boundaries can resynchronize after exhausted delivery.
    if (s.desired === status && (s.pending || s.running)) return Promise.resolve();
    s.wait?.();
    s.wait = undefined;
    s.desired = status;
    s.revision++;
    s.tries = 0;
    if (s.ack === status) return Promise.resolve();
    s.pending = true;
    const firstAttempt = new Promise(resolve => { s.wait = resolve; });
    pump(s);
    return firstAttempt;
  }

  function active(s) {
    if (s.closed || s.idle) return;
    s.idle = setTimeout(() => {
      s.idle = undefined;
      if (s.closed || s.desired !== "working") return;
      try {
        if (s.ctx.isIdle()) { s.busy = false; ended(s, false); void desire(s, "finished"); return; }
        active(s);
      } catch { stop(s); }
    }, 250);
  }

  // An extension's dialog waits for the user, or not any more. Pi does not wait for these handlers,
  // so what was said before goes first. It is no turn, and says nothing of one.
  async function shows(s) {
    while (s.running) await s.sending;
    const status = s.asks ? "needs-you" : s.busy ? "working" : "finished";
    if (s.closed || s.desired === status) return;
    s.turn = undefined;
    const sent = desire(s, status);
    if (status === "working") active(s);
    await sent;
  }
  for (const [event, asks] of [["ui_prompt_start", true], ["ui_prompt_end", false]]) {
    pi.on(event, async () => {
      if (!session || session.closed) return;
      session.asks = asks;
      await shows(session);
    });
  }

  pi.on("session_start", async (event, ctx) => {
    stop(session);
    const s = session = { ctx, closed: false, running: false, pending: false, revision: 0, tries: 0 };
    try {
      const sm = ctx.sessionManager;
      s.sid = validId(sm.getSessionId());
      s.reason = REASONS.includes(event?.reason) ? event.reason : undefined;
      s.seq = ++shared.seq;
      shared.dir ??= typeof sm.getSessionDir() === "string" ? sm.getSessionDir() : undefined;
    } catch { s.sid = undefined; }
    try {
      const status = ctx.isIdle() ? "finished" : "working";
      s.busy = status === "working";
      const sent = desire(s, status);
      if (s.busy) active(s);
      listen(s);
      await sent;
    } catch { stop(s); }
  });
  for (const event of ["before_agent_start", "agent_start", "session_before_compact"]) {
    pi.on(event, async said => {
      if (event === "session_before_compact") {
        // Pi makes room first and then goes on with the message it accepted.
        handed.filter(one => one.compacts || one.seen).forEach(confirm);
      }
      if (event === "before_agent_start") {
        has(said?.prompt);
        const expanded = handed.find(one => one.expands && one.seen);
        if (expanded) confirm(expanded);
      }
      const s = session;
      if (!s || s.closed) return;
      if (!s.read) began(s, event === "before_agent_start" ? said?.prompt : undefined);
      s.busy = true;
      const sent = desire(s, "working");
      active(s);
      await sent;
      if (s.asks) await shows(s);
    });
  }
  // Into a run that goes on, Pi queues it after this; without one, before_agent_start follows.
  pi.on("input", said => {
    if (said?.source !== "extension") return;
    if (said.streamingBehavior) return has(said.text);
    for (const one of handed) if (one.text === said.text) one.seen = true;
  });
  pi.on("message_start", said => {
    const message = said?.message;
    if (message?.role !== "user") return;
    const text = textOf(message);
    // Now its model reads it.
    if (session && text) session.read = [...(session.read ?? []), text].slice(-MESSAGES);
    if (handed.length) has(text);
  });
  pi.on("agent_end", said => {
    const last = (said?.messages ?? []).filter(message => message?.role === "assistant").pop();
    if (session) session.failed = last?.stopReason === "error";
  });
  // agent_end can be followed by retries, compaction or queued continuations.
  pi.on("agent_settled", async said => {
    const s = session;
    if (!s || s.closed) return;
    clearTimeout(s.idle);
    s.idle = undefined;
    s.busy = false;
    ended(s, said?.aborted === true);
    await desire(s, "finished");
    if (s.asks) await shows(s);
  });
  // The header of session file `file` as Pi reads it: blank and malformed lines skipped,
  // the first parsed entry. Reads at most 64 KiB.
  function header(file) {
    const fd = openSync(file, "r");
    try {
      const buf = Buffer.alloc(64 * 1024);
      const n = readSync(fd, buf, 0, buf.length, 0);
      for (const line of buf.subarray(0, n).toString("utf8").split("\n")) {
        if (!line.trim()) continue;
        let entry;
        try { entry = JSON.parse(line); } catch { continue; }
        if (!entry) continue;
        return entry.type === "session" ? entry : undefined;
      }
    } finally { closeSync(fd); }
    return undefined;
  }

  // A move without a summary changes only the leaf in memory; write it as the last entry.
  pi.on("session_tree", (_event, ctx) => {
    try {
      const sm = ctx.sessionManager;
      const file = sm.getSessionFile();
      if (typeof file !== "string" || !shared.dir || !shared.cwd) return;
      // The transcript itself: persisted, really in the session directory Pi started with,
      // and run in the directory Pi started in.
      const path = real(file), dir = real(shared.dir);
      if (!path || !dir || dirname(path) !== dir) return;
      const h = header(path);
      if (!h || typeof h.cwd !== "string" || real(h.cwd) !== shared.cwd) return;
      const entries = sm.getEntries();
      if (entries.length && sm.getLeafId() !== entries[entries.length - 1].id) pi.appendEntry("ottiri.leaf", {});
    } catch { /* never disturb Pi */ }
  });
  pi.on("session_shutdown", () => { stop(session); session = undefined; silence(); });
}
