// Actual production Worker bundle, signed tokens and loopback WebSockets. The only runtime
// test adapter controls time; crypto, storage, admission, staging and routing are unchanged.
import { afterAll, beforeAll, expect, test } from "vitest";
import { spawn, type ChildProcess } from "node:child_process";
import { mkdtempSync, mkdirSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { resolve } from "node:path";
import { createServer } from "node:net";
import { encode } from "../../src/b64.ts";
import type { Enrollment, RosterChange } from "../../src/membership.ts";
import type { Roster } from "../../src/roster.ts";
import { leaveMessage } from "../../src/wire.ts";
import { readMessage, type ProposalHandle } from "../../src/proposal.ts";
import { consent, eid as id, genesis, Keys, TestChain, tokenHash, memberOf, signRoster } from "../helpers.ts";
let proc: ChildProcess, url: string, dir: string;
let workerdBin: string, workerdPort: number;
const sockets: WebSocket[] = [];
beforeAll(async () => {
  const port = await new Promise<number>(ok => { const s = createServer(); s.listen(0, "127.0.0.1", () => { const p = (s.address() as {
    port: number;
  }).port; s.close(() => ok(p)); }); });
  url = `ws://127.0.0.1:${port}`;
  dir = mkdtempSync(`${tmpdir()}/ottiri-workerd-`);
  mkdirSync(`${dir}/data`);
  const base = resolve("node_modules/@cloudflare"), bin = readdirSync(base).map(p => `${base}/${p}/bin/workerd`).find(p => p.includes("workerd-linux"))!;
  workerdBin=bin;workerdPort=port;
  await launchWorkerd(process.env.TEST_QUOTA ? { QUOTA_FRAMES_PER_DAY: process.env.TEST_QUOTA } : {});
});
async function launchWorkerd(overrides: Record<string,string> = {}){
  const env = {...process.env};
  for (const k of ["RELAY_ORIGIN","HOSTED","GATEWAY_PUBLIC_KEYS","AUTH_TIMEOUT_MS","QUOTA_FRAMES_PER_DAY","PAIR_OPENS_PER_MINUTE","PAIR_MAX_SLOTS","PAIR_MAX_SLOTS_PER_PREFIX","PAIR_TTL_MS","CLIENT_IP_HEADER","PUSH_GATEWAY_URL","FOREGROUND_LEASE_MS"]) delete env[k];
  Object.assign(env,overrides);
  proc = spawn(workerdBin, ["serve", "workerd/config.test.capnp", "--experimental", `--socket-addr=http=127.0.0.1:${workerdPort}`, `--directory-path=disk=${dir}/data`], { stdio: process.env.WD_LOG ? "inherit" : "ignore", env });
  for (let i = 0; i < 200; i++) {
    try {
      if ((await fetch(url.replace("ws:", "http:") + "/healthz")).ok)
        return;
    }
    catch { }
    await new Promise(r => setTimeout(r, 50));
  }
  throw Error("local workerd failed to start");
}
afterAll(async () => { for (const s of sockets)
  s.close(); if (proc) {
  proc.kill();
  await new Promise(r => proc.once("exit", r));
} if (dir)
  rmSync(dir, { recursive: true, force: true }); });
// Test messages are decoded JSON frames from real sockets, not injected verifier outcomes.
type Frame = Record<string, any>;
class Socket {
  ws: WebSocket;
  queue: Frame[] = [];
  wake: (() => void) | undefined;
  challenge: Frame | undefined;
  constructor(ring: string) { this.ws = new WebSocket(`${url}/v1/ring/${ring}`); sockets.push(this.ws); this.ws.addEventListener("message", e => { this.queue.push(JSON.parse(String(e.data))); this.wake?.(); }); }
  send(v: object) { this.ws.send(JSON.stringify(v)); }
  async next(): Promise<Frame> { const until = Date.now() + 5000; while (!this.queue.length) {
    if (Date.now() > until)
      throw Error("frame timeout");
    await new Promise<void>(r => { this.wake = r; setTimeout(r, 50); });
  } return this.queue.shift()!; }
  async until(p: (f: Frame) => boolean) { for (let i = 0; i < 100; i++) {
    const f = await this.next();
    if (p(f))
      return f;
  } throw Error("too many unrelated frames"); }
  async ready() { return this.challenge ??= (await this.until(f => f.t === "challenge")); }
  async request(f: Frame) { this.send(f); return this.until(r => r.id === f.id); }
  async auth(f: Fixture, k: Keys, tokens: string[] = f.tokens) { const c = await this.ready(); if (tokens.length)
    this.send({ t: "auth.chain", rosters: tokens }); this.send({ t: "auth", signKey: k.signKey, sig: encode(k.sign(`ottiri-relay-auth-v1\n${url}\n${f.ring}\n${c.nonce}\n${k.signKey}`)) }); return this.until(r => r.t === "welcome" || r.t === "error"); }
  async close() { if (this.ws.readyState !== WebSocket.OPEN)
    return; this.ws.close(); await new Promise<void>(ok => this.ws.addEventListener("close", () => ok(), { once: true })); await new Promise(r => setTimeout(r, 30)); }
}
let seed = 20;
/** A Ring of two computers: `a` with its Daemon `d` (enrollment 5), and `b` with `e` (enrollment 2). `f` joins. */
class Fixture {
  a = new Keys(seed++);
  b = new Keys(seed++);
  d = new Keys(seed++);
  e = new Keys(seed++);
  f = new Keys(seed++);
  ring = new TestChain(this.a, url).ringId;
  tokens: string[] = [];
  head!: Roster;
  now = Math.floor(Date.now() / 1000);
  async clock(at: number) { this.now = at; expect((await fetch(`${url.replace("ws:", "http:")}/__test/clock/${this.ring}?at=${at * 1000}`)).ok).toBe(true); }
  async start() {
    await this.clock(this.now);
    this.head = genesis(url, this.now, [[this.a, this.d], [this.b, this.e]], [5, 2]);
    this.tokens = [signRoster(this.head, this.a)];
    const s = new Socket(this.ring);
    expect((await s.auth(this, this.a)).t).toBe("welcome");
    return s;
  }
  next(change: RosterChange, k: Keys, edit: (r: Roster) => void = () => { }, proofs: Keys[] = []) {
    const r = structuredClone(this.head);
    r.version++;
    r.prev = tokenHash(this.tokens.at(-1)!);
    r.issuedAt = this.now;
    r.signedBy = k.signKey;
    r.membership.change = change;
    edit(r);
    if (proofs.length) consent(r, proofs);
    return { r, token: signRoster(r, k) };
  }
  /** `k` removes the enrollment `unit` and its members. */
  remove(unit: string, k: Keys) {
    return this.next({ type: "remove", enrollmentId: unit }, k, r => {
      const gone = r.membership.enrollments.find(e => e.id === unit)!.members;
      r.members = r.members.filter(m => !gone.includes(m.signKey));
      r.membership.enrollments = r.membership.enrollments.filter(e => e.id !== unit);
      r.membership.retired.push(unit);
    });
  }
  commit(c: {
    r: Roster;
    token: string;
  }) { this.tokens.push(c.token); this.head = c.r; }
  enroll(k = this.a) { return this.next({ type: "enroll", enrollmentId: id(6), proofs: [] }, k, r => { r.members.push(memberOf(this.f, "new", "daemon", this.now)); r.membership.enrollments.push({ id: id(6), kind: "daemon", members: [this.f.signKey], enrolledAt: this.now }); }, [this.f]); }
  async connect(k: Keys) { const s = new Socket(this.ring); expect((await s.auth(this, k, [])).t).toBe("welcome"); return s; }
  async leave(s: Socket, k: Keys, target: Enrollment, pinVersion = this.head.version, pinHash = tokenHash(this.tokens.at(-1)!), since = pinVersion) { const c = await s.ready(); return s.request({ t: "leave.sync", id: 80, since, pinVersion, pinHash, target, signKey: k.signKey, sig: encode(k.sign(leaveMessage(url, this.ring, c.nonce, k.signKey, target, pinVersion, pinHash, since))) }); }
}
test("a new Ring is created over loopback by connecting with its version 1, and is still there after hibernation", async () => {
  const f = new Fixture();
  await f.start();
  await fetch(`${url.replace("ws:", "http:")}/__test/evict?ws=hibernate`);
  const other = new Socket(f.ring);
  expect((await other.ready()).rosterVersion).toBe(1);
  expect(await other.auth(f, f.b, [])).toMatchObject({ t: "welcome", rosterVersion: 1 });
});
test("group removal immediately closes both identities and blocks subsequent envelope routing", async () => {
  const f = new Fixture(), a = await f.start(), d = await f.connect(f.d), b = await f.connect(f.b);
  const before = encode(new TextEncoder().encode("before-removal"));
  d.send({ t: "env", to: f.b.signKey, payload: before });
  expect(await b.until(r => r.t === "env")).toMatchObject({ from: f.d.signKey, payload: before });
  b.send({ t: "env", to: f.d.signKey, payload: before });
  expect(await d.until(r => r.t === "env")).toMatchObject({ from: f.b.signKey, payload: before });
  const c = f.remove(id(5), f.b);
  expect((await b.request({ t: "roster.put", id: 10, roster: c.token })).t).toBe("ok");
  f.commit(c);
  expect((await a.until(r => r.t === "error")).code).toBe("removed");
  expect((await d.until(r => r.t === "error")).code).toBe("removed");
  const retry = new Socket(f.ring);
  expect((await retry.auth(f, f.d, [])).code).toBe("not_member");
  const after = encode(new TextEncoder().encode("after-removal"));
  for (const key of [f.a.signKey, f.d.signKey]) {
    b.send({ t: "env", to: key, payload: after });
    expect(await b.until(r => r.t === "error" && r.to === key)).toMatchObject({ code: "unknown_recipient", to: key });
  }
  // The active sender's round trip provides a serial Worker barrier after both attempts.
  expect((await b.request({ t: "roster.get", id: 92, since: f.head.version })).rosters).toEqual([]);
  expect(a.queue.some(r => r.t === "env" && r.payload === after)).toBe(false);
  expect(d.queue.some(r => r.t === "env" && r.payload === after)).toBe(false);
});
test("a device leaves over its cleanup connection: its unit is removed for everyone, and a later query still shows the removal", async () => {
  const f = new Fixture(), a = await f.start(), b = await f.connect(f.b);
  const target = f.head.membership.enrollments.find(e => e.id === id(5))!, cleanup = new Socket(f.ring);
  expect((await f.leave(cleanup, f.d, target)).t).toBe("roster.chain");
  // Only its own removal of that unit is taken.
  for (const other of [f.remove(id(2), f.d), f.remove(id(5), f.a), f.enroll()])
    expect(await cleanup.request({ t: "leave.put", id: 16, roster: other.token })).toMatchObject({ t: "error", code: "roster_invalid" });
  const remove = f.remove(id(5), f.d);
  expect((await cleanup.request({ t: "leave.put", id: 17, roster: remove.token })).t).toBe("ok");
  f.commit(remove);
  expect((await b.until(r => r.t === "roster")).roster).toBe(remove.token);
  expect((await a.until(r => r.t === "error")).code).toBe("removed");
  expect((await new Socket(f.ring).auth(f, f.a, [])).code).toBe("not_member");
  const absent = new Socket(f.ring);
  expect((await f.leave(absent, f.d, target, remove.r.version - 1, remove.r.prev!, remove.r.version - 1)).rosters).toContain(remove.token);
});
test("cleanup query proof cannot authenticate or route traffic", async () => {
  const f = new Fixture();
  await f.start();
  const target = f.head.membership.enrollments.find(e => e.id === id(5))!, s = new Socket(f.ring);
  const c = await s.ready();
  const sig = encode(f.d.sign(leaveMessage(url, f.ring, c.nonce, f.d.signKey, target, f.head.version, tokenHash(f.tokens.at(-1)!), f.head.version)));
  s.send({ t: "auth", signKey: f.d.signKey, sig });
  expect((await s.until(r => r.t === "error")).code).toBe("bad_signature");
  const lane = new Socket(f.ring);
  expect((await f.leave(lane, f.d, target)).t).toBe("roster.chain");
  lane.send({ t: "env", to: f.b.signKey, payload: encode(new Uint8Array([1])) });
  expect((await lane.until(r => r.t === "error")).code).toBe("bad_request");
});
test("the chain and a removal survive an actual workerd process restart", async () => {
  const f = new Fixture(), a = await f.start(), b = await f.connect(f.b);
  const c = f.remove(id(5), f.b);
  expect((await b.request({ t: "roster.put", id: 30, roster: c.token })).t).toBe("ok");
  f.commit(c);
  await a.until(r => r.t === "error");
  await stopped();
  await launchWorkerd();
  expect((await new Socket(f.ring).auth(f, f.a, [])).code).toBe("not_member");
  const back = new Socket(f.ring);
  expect(await back.auth(f, f.b, [])).toMatchObject({ t: "welcome", rosterVersion: 2 });
  expect((await back.request({ t: "roster.get", id: 31, since: 0 })).rosters).toEqual(f.tokens);
});


// These are Worker resource/admission tests, not a substitute for the Rust real-XXpsk3
// exchange contracts. The Worker treats context as opaque; only the encrypted peers can
// compare it with their actual final transcript before producing enrollment consent.
async function frozenProposal(f: Fixture, s: Socket, operation = id(130), context = encode(crypto.getRandomValues(new Uint8Array(32))), kind: "daemon" | "mobile" = "daemon", by: Keys = f.a) {
    const r = structuredClone(f.head);
    r.version++;
    r.prev = tokenHash(f.tokens.at(-1)!);
    r.signedBy = by.signKey;
    r.issuedAt = f.now;
    r.members.push(memberOf(f.f, "guest", kind, f.now));
    r.membership.change = { type: "enroll", enrollmentId: id(131), proofs: [] };
    r.membership.enrollments.push({ id: id(131), kind, members: [f.f.signKey], enrolledAt: f.now });
    const create = { t: "proposal.create", id: 300, operation, context, head: tokenHash(f.tokens.at(-1)!), guest: f.f.signKey, expiresAt: f.now + 600, proposal: JSON.stringify(r) };
    const reply = await s.request(create);
    expect(reply.t, JSON.stringify(reply)).toBe("proposal.created");
    return { handle: reply.handle as ProposalHandle, create, r };
}
async function proposalRead(f: Fixture, handle: ProposalHandle) {
    const s = new Socket(f.ring), c = await s.ready();
    s.send({ t: "proposal.read", handle, sig: encode(f.f.sign(readMessage(handle, url, c.nonce))) });
    const ready = await s.next();
    expect(ready.t, JSON.stringify(ready)).toBe("proposal.ready");
    return s;
}
async function stopped() { if (proc.exitCode !== null || proc.signalCode !== null)
    return; const exited = new Promise(r => proc.once("exit", r)); proc.kill("SIGKILL"); await exited; }
async function closed(s: Socket) { if (s.ws.readyState === WebSocket.CLOSED)
    return; await new Promise<void>((ok, bad) => { const timer = setTimeout(() => bad(Error("socket did not close")), 3000); s.ws.addEventListener("close", () => { clearTimeout(timer); ok(); }, { once: true }); }); }
test("proposal read-only phase survives ordinary auth deadline and hibernation with persisted cursor/replay budget then absolute expiry closes it", async () => {
    const f = new Fixture(), creator = await f.start();
    const { handle } = await frozenProposal(f, creator);
    const reader = await proposalRead(f, handle);
    await f.clock(f.now + 20); // beyond ordinary10-second preauth timeout, no credential renewal
    await fetch(`${url.replace("ws:", "http:")}/__test/evict?ws=hibernate`);
    reader.send({ t: "proposal.get", cursor: 0 });
    const page = await reader.next();
    expect(page.t).toBe("proposal.page");
    expect(page.chain).toEqual(f.tokens);
    await reader.close();
    const resumed = await proposalRead(f, handle);
    resumed.send({ t: "proposal.get", cursor: 0 });
    expect((await resumed.next()).t).toBe("proposal.page");
    await fetch(`${url.replace("ws:", "http:")}/__test/evict?ws=hibernate`);
    resumed.send({ t: "proposal.get", cursor: 0 });
    expect((await resumed.next()).t).toBe("error");
    await closed(resumed);
    const expiring = await proposalRead(f, handle);
    await f.clock(handle.expiresAt);
    expiring.send({ t: "proposal.get", cursor: 0 });
    await closed(expiring);
    const denied = new Socket(f.ring), challenge = await denied.ready();
    denied.send({ t: "proposal.read", handle, sig: encode(f.f.sign(readMessage(handle, url, challenge.nonce))) });
    expect((await denied.next()).code).toBe("bad_signature");
});
test("proposal rejects duplicate approver/guest operation, invalid unsigned deltas, extending deadlines and wrong creation roles", async () => {
    const f = new Fixture(), creator = await f.start();
    const { handle, create } = await frozenProposal(f, creator);
    expect((await creator.request({ ...create, id: 301 })).code).toBe("too_many");
    expect((await creator.request({ t: "proposal.cancel", id: 302, grant: handle.grant })).t).toBe("ok");
    for (const mutation of [{ expiresAt: f.now + 901 }, { head: id(222) }, { guest: f.a.signKey }, { proposal: create.proposal.replace('"proofs":[]', '"proofs":[{}]') }])
        expect((await creator.request({ ...create, ...mutation, id: 303 })).t).toBe("error");
    const daemon = await f.connect(f.d);
    expect((await daemon.request({ ...create, id: 304 })).code).toBe("roster_invalid");
    const again = await creator.request({ ...create, id: 305 });
    expect(again.t).toBe("proposal.created");
});
test("a phone (Mobile unit) is a proposal guest; a Mobile unit with another member role is not", async () => {
    const f = new Fixture(), creator = await f.start();
    const { handle, create, r } = await frozenProposal(f, creator, id(132), undefined, "mobile");
    expect(handle.guest).toBe(f.f.signKey);
    const reader = await proposalRead(f, handle);
    reader.send({ t: "proposal.get", cursor: 0 });
    const page = await reader.next();
    expect(page.t).toBe("proposal.page");
    await reader.close();
    expect((await creator.request({ t: "proposal.cancel", id: 320, grant: handle.grant })).t).toBe("ok");
    const wrong = structuredClone(r);
    wrong.members.find(m => m.signKey === f.f.signKey)!.role = "daemon";
    const refused = await creator.request({ ...create, id: 321, proposal: JSON.stringify(wrong) });
    expect(refused.code).toBe("roster_invalid");
});
test("accepted head change and creator revocation invalidate live proposal readers without stale head reads", async () => {
    const f = new Fixture(), creator = await f.start();
    const { handle } = await frozenProposal(f, creator);
    const reader = await proposalRead(f, handle);
    const removal = f.remove(id(2), f.a);
    expect((await creator.request({ t: "roster.put", id: 310, roster: removal.token })).t).toBe("ok");
    await closed(reader);
    const f2 = new Fixture(), a = await f2.start(), b = await f2.connect(f2.b);
    const second = await frozenProposal(f2, a);
    const read2 = await proposalRead(f2, second.handle);
    const revoked = f2.remove(id(5), f2.b);
    expect((await b.request({ t: "roster.put", id: 311, roster: revoked.token })).t).toBe("ok");
    await closed(read2);
});
test("proposal cannot revive a lost creating connection after production process restart", async () => {
    const f = new Fixture(), creator = await f.start();
    const { handle } = await frozenProposal(f, creator);
    const reader = await proposalRead(f, handle);
    await stopped();
    await closed(reader);
    await launchWorkerd();
    const denied = new Socket(f.ring), c = await denied.ready();
    denied.send({ t: "proposal.read", handle, sig: encode(f.f.sign(readMessage(handle, url, c.nonce))) });
    expect((await denied.next()).code).toBe("bad_signature");
});
test("proposal reads consume Ring daily quota with no metadata on rejection; counters and32-refusal close survive hibernation", async () => {
    await stopped();
    await launchWorkerd({ QUOTA_FRAMES_PER_DAY: "12" });
    try {
        const f = new Fixture(), creator = await f.start();
        const { handle } = await frozenProposal(f, creator);
        const reader = await proposalRead(f, handle);
        reader.send({ t: "proposal.get", cursor: 0 });
        expect((await reader.next()).t).toBe("proposal.page");
        for (let i = 0; i < 9; i++) {
            reader.ws.send(' {"t":"ping"}');
            expect((await reader.next()).t).toBe("pong");
        }
        for (let i = 0; i < 32; i++) {
            if (i === 15)
                await fetch(`${url.replace("ws:", "http:")}/__test/evict?ws=hibernate`);
            reader.send({ t: "proposal.get", cursor: 0 });
            const reply = await reader.next();
            expect(reply.t).toBe("error");
            expect(reply.code).toBe("quota");
        }
        await closed(reader);
        const next = new Socket(f.ring), c = await next.ready();
        next.send({ t: "proposal.read", handle, sig: encode(f.f.sign(readMessage(handle, url, c.nonce))) });
        expect((await next.next()).code).toBe("quota");
    }
    finally {
        await stopped();
        await launchWorkerd();
    }
});

for (const operation of ["proposal.create", "proposal.cancel"] as const) {
    test(`${operation} exhausted creator quota retains request ID and32-refusal close`, async () => {
        await stopped();
        await launchWorkerd({ QUOTA_FRAMES_PER_DAY: "12" });
        try {
            const f = new Fixture(), creator = await f.start();
            const { handle, create } = await frozenProposal(f, creator);
            if (operation === "proposal.create")
                expect((await creator.request({ t: "proposal.cancel", id: 700, grant: handle.grant })).t).toBe("ok");
            // Stop at the first typed quota refusal without depending on fixture setup's
            // counted-frame total. That refusal is the creator's first of32.
            let exhausted = false;
            for (let i = 0; i <= 12; i++) {
                creator.ws.send(' {"t":"ping"}');
                const reply = await creator.next();
                if (reply.t === "error") {
                    expect(reply.code).toBe("quota");
                    exhausted = true;
                    break;
                }
                expect(reply.t).toBe("pong");
            }
            expect(exhausted).toBe(true);
            const frame = operation === "proposal.create" ? create : { t: operation, grant: handle.grant };
            for (let i = 0; i < 31; i++) {
                const id = 701 + i;
                creator.send({ ...frame, id });
                expect(await creator.next()).toEqual({ t: "error", code: "quota", id });
                if (i < 30)
                    expect(creator.ws.readyState).toBe(WebSocket.OPEN);
            }
            await closed(creator);
        }
        finally {
            await stopped();
            await launchWorkerd();
        }
    });
}

// A phone approves a Device Code, and a former member reads its removal.
async function withPhone(f: Fixture, creator: Socket, phone: Keys) {
    const c = f.next({ type: "enroll", enrollmentId: id(140), proofs: [] }, f.a, r => { r.members.push(memberOf(phone, "phone", "mobile", f.now)); r.membership.enrollments.push({ id: id(140), kind: "mobile", members: [phone.signKey], enrolledAt: f.now }); }, [phone]);
    expect((await creator.request({ t: "roster.put", id: 400, roster: c.token })).t).toBe("ok");
    f.commit(c);
    return f.connect(phone);
}
test("mobile creator accepted: a phone creates an Enroll proposal and its guest reads it", async () => {
    const f = new Fixture(), creator = await f.start(), phone = new Keys(seed++);
    const p = await withPhone(f, creator, phone);
    const { handle, r } = await frozenProposal(f, p, id(141), undefined, "daemon", phone);
    expect(r.signedBy).toBe(phone.signKey);
    expect(handle.guest).toBe(f.f.signKey);
    // The grant stays valid for a phone creator (proposal.read and proposal.get re-check it).
    const reader = await proposalRead(f, handle);
    reader.send({ t: "proposal.get", cursor: 0 });
    const page = await reader.next();
    expect(page.t, JSON.stringify(page)).toBe("proposal.page");
    expect(page.chain).toEqual(f.tokens);
    await reader.close();
});
test("daemon creator refused (authority): a Daemon cannot create an Enroll proposal", async () => {
    const f = new Fixture(), creator = await f.start(), daemon = await f.connect(f.d);
    for (const by of [f.d, f.a]) {
        const r = structuredClone(f.head);
        r.version++;
        r.prev = tokenHash(f.tokens.at(-1)!);
        r.signedBy = by.signKey;
        r.issuedAt = f.now;
        r.members.push(memberOf(f.f, "guest", "daemon", f.now));
        r.membership.change = { type: "enroll", enrollmentId: id(142), proofs: [] };
        r.membership.enrollments.push({ id: id(142), kind: "daemon", members: [f.f.signKey], enrolledAt: f.now });
        const create = { t: "proposal.create", id: 410, operation: id(143), context: encode(new Uint8Array(32).fill(7)), head: tokenHash(f.tokens.at(-1)!), guest: f.f.signKey, expiresAt: f.now + 600, proposal: JSON.stringify(r) };
        expect(await daemon.request(create)).toEqual({ t: "error", code: "roster_invalid", id: 410, detail: "authority" });
    }
    await creator.close();
});
test("removed member leave.sync returns chain including its removal; leave.put after removal refused; a never-member is refused", async () => {
    const f = new Fixture(), a = await f.start(), b = await f.connect(f.b);
    const target = f.head.membership.enrollments.find(e => e.id === id(5))!, pinVersion = f.head.version, pinHash = tokenHash(f.tokens.at(-1)!);
    // Another Desktop removes the Computer (Desktop a + Daemon d).
    const removal = f.remove(id(5), f.b);
    expect((await b.request({ t: "roster.put", id: 420, roster: removal.token })).t).toBe("ok");
    f.commit(removal);
    expect((await a.until(r => r.t === "error")).code).toBe("removed");
    // Both keys of the removed Computer still read the chain from their pin, removal included.
    for (const k of [f.a, f.d]) {
        const s = new Socket(f.ring), chain = await f.leave(s, k, target, pinVersion, pinHash, pinVersion);
        expect(chain.t, JSON.stringify(chain)).toBe("roster.chain");
        expect(chain.rosters).toContain(removal.token);
        // A self-removal sent after the removal is refused: the unit and its keys are gone.
        const late = f.next({ type: "remove", enrollmentId: id(5) }, k);
        const refused = await s.request({ t: "leave.put", id: 421, roster: late.token });
        expect(refused, JSON.stringify(refused)).toMatchObject({ t: "error", code: "roster_invalid", id: 421 });
        await s.close();
    }
    expect(f.head).toBe(removal.r);
    // A key that was never a member: neither with the real target nor with a forged one.
    const stranger = new Keys(seed++), forged = { ...target, members: [stranger.signKey] };
    for (const t of [target, forged]) {
        const s = new Socket(f.ring), c = await s.ready();
        s.send({ t: "leave.sync", id: 423, since: pinVersion, pinVersion, pinHash, target: t, signKey: stranger.signKey, sig: encode(stranger.sign(leaveMessage(url, f.ring, c.nonce, stranger.signKey, t, pinVersion, pinHash, pinVersion))) });
        expect(await s.until(r => r.t === "error" || r.t === "roster.chain")).toEqual({ t: "error", code: "bad_signature" });
        await closed(s);
    }
    expect((await b.request({ t: "roster.get", id: 422, since: f.head.version })).rosters).toEqual([]);
});
test("a device stays a member however long it is offline", async () => {
    const f = new Fixture(), s = await f.start();
    const phone = new Keys(seed++);
    const p = await withPhone(f, s, phone);
    await s.close();
    // Ten years offline for the Computer; the phone stays connected.
    await f.clock(f.now + 10 * 365 * 86400);
    const back = new Socket(f.ring);
    expect((await back.auth(f, f.a, [])).t).toBe("welcome");
    expect((await new Socket(f.ring).auth(f, f.d, [])).t).toBe("welcome");
    await p.close();
    await f.clock(f.now + 10 * 365 * 86400);
    expect((await new Socket(f.ring).auth(f, phone, [])).t).toBe("welcome");
    expect((await back.request({ t: "roster.get", id: 432, since: f.head.version })).rosters).toEqual([]);
});

// Clock skew (ottiri-protocol MAX_CLOCK_SKEW_SECS = 300): the approver stamps issuedAt, the joining
// machine the intent and consent expiry, each with its own clock; the Relay allows 300 s either way.
function skewedEnroll(f: Fixture, at: number, expiresAt: number | null, n = 150) {
    const guest = new Keys(seed++), r = structuredClone(f.head);
    r.version++;
    r.prev = tokenHash(f.tokens.at(-1)!);
    r.signedBy = f.a.signKey;
    r.issuedAt = at;
    r.members.push(memberOf(guest, `guest ${n}`, "daemon", at));
    r.membership.change = { type: "enroll", enrollmentId: id(n), proofs: [] };
    r.membership.enrollments.push({ id: id(n), kind: "daemon", members: [guest.signKey], enrolledAt: at });
    if (expiresAt !== null) consent(r, [guest], expiresAt);
    return { guest, r, token: signRoster(r, f.a) };
}
test("clock skew: proposals from an approver or joiner up to 300 s off the Relay are created, beyond are refused", async () => {
    const f = new Fixture(), creator = await f.start();
    const t0 = f.now;
    await f.clock(t0 + 60); // the head was issued 60 s ago
    const n = f.now;
    const cases: [string, number, number, string | null][] = [
        ["approver +30 s", n + 30, n + 120, null],
        ["approver -30 s", n - 30, n + 120, null],
        ["joiner +30 s", n, n + 630, null],
        ["approver and joiner both +300 s", n + 300, n + 900, null],
        ["approver +300 s, intent expiring sooner", n + 300, n + 1, null],
        ["joiner +300 s", n, n + 900, null],
        ["approver +301 s", n + 301, n + 600, "proposal"],
        ["approver +400 s", n + 400, n + 600, "proposal"],
        ["joiner +301 s", n, n + 901, "bounds"],
        ["intent expiry 901 s after issuedAt", n - 60, n + 841, "proposal"],
        ["expired at the Relay", n, n, "bounds"],
    ];
    let i = 0;
    for (const [what, at, expiresAt, refused] of cases) {
        const { guest, r } = skewedEnroll(f, at, null);
        const reply = await creator.request({ t: "proposal.create", id: 600 + i, operation: id(160 + i++), context: encode(new Uint8Array(32).fill(9)), head: tokenHash(f.tokens.at(-1)!), guest: guest.signKey, expiresAt, proposal: JSON.stringify(r) });
        if (refused === null) {
            expect(reply.t, `${what}: ${JSON.stringify(reply)}`).toBe("proposal.created");
            expect((await creator.request({ t: "proposal.cancel", id: 700 + i, grant: reply.handle.grant })).t).toBe("ok");
        }
        else
            expect(reply, what).toMatchObject({ t: "error", code: "roster_invalid", detail: refused });
    }
});
test("clock skew: a completed Roster from an approver up to 300 s ahead is admitted; consent may precede issuedAt by the skew; rollback stays strict", async () => {
    const f = new Fixture(), creator = await f.start();
    const t0 = f.now; // the head's issuedAt
    // An approver 30 s behind the head's issuer (and the Relay) clamps its stamp to the head's
    // (Rust `enroll_proposal`); the unclamped stamp would roll the clock back and is refused.
    expect((await creator.request({ t: "roster.put", id: 800, roster: skewedEnroll(f, t0 - 30, t0 + 570).token })).code).toBe("roster_invalid");
    const clamped = skewedEnroll(f, t0, t0 + 570);
    expect((await creator.request({ t: "roster.put", id: 801, roster: clamped.token })).t).toBe("ok");
    f.commit(clamped);
    // Joiner 30 s ahead, approved at once: consent expires 630 s after issuedAt.
    const joinerAhead = skewedEnroll(f, t0, t0 + 630, 151);
    expect((await creator.request({ t: "roster.put", id: 802, roster: joinerAhead.token })).t).toBe("ok");
    f.commit(joinerAhead);
    // Approver 30 s ahead of the Relay, near the end of the joiner's window: consent expiry before
    // the approver's issuedAt, within the skew.
    const ahead = skewedEnroll(f, t0 + 30, t0 + 10, 152);
    expect((await creator.request({ t: "roster.put", id: 803, roster: ahead.token })).t).toBe("ok");
    f.commit(ahead);
    // Beyond the bound: issuedAt 301 or 400 s ahead of the Relay; consent 901 s after issuedAt. (A
    // consent more than 300 s before issuedAt cannot reach here: see the consentWindow unit test.)
    // The Relay-time checks (admission) answer roster_conflict, the consent window roster_invalid.
    for (const [at, expiresAt, code] of [[t0 + 301, t0 + 600, "roster_conflict"], [t0 + 400, t0 + 600, "roster_conflict"], [t0 + 30, t0 + 30 + 901, "roster_invalid"]] as const)
        expect((await creator.request({ t: "roster.put", id: 804, roster: skewedEnroll(f, at, expiresAt, 153).token })).code, `${at - t0} ${expiresAt - t0}`).toBe(code);
    // The consent's own expiry stays exact at Relay time.
    await f.clock(t0 + 31);
    expect((await creator.request({ t: "roster.put", id: 805, roster: skewedEnroll(f, t0 + 30, t0 + 30, 154).token })).code).toBe("roster_conflict");
    expect((await creator.request({ t: "roster.put", id: 806, roster: skewedEnroll(f, t0 + 31, t0 + 31, 155).token })).t).toBe("ok");
});

// The Cloudflare free tier allows 100,000 Durable Object rows written a day for the whole
// account; once they are used up the Relay fails for every Ring.
async function rowsWritten(ring: string): Promise<{ put: number; delete: number; setAlarm: number; total: number; keys: string[] }> {
  return (await fetch(`${url.replace("ws:", "http:")}/__test/writes/${ring}`)).json() as never;
}
test("a Ring writes no row to relay a frame, to reconnect a known member, or while it idles", async () => {
  const f = new Fixture(), a = await f.start(), d = await f.connect(f.d), b = await f.connect(f.b);
  const payload = encode(new Uint8Array(900));
  const before = await rowsWritten(f.ring);
  for (let i = 0; i < 200; i++) {
    d.send({ t: "env", to: f.b.signKey, payload });
    b.send({ t: "env", to: f.d.signKey, payload });
  }
  for (let i = 0; i < 200; i++) await b.until(r => r.t === "env");
  for (let i = 0; i < 200; i++) await d.until(r => r.t === "env");
  expect((await a.request({ t: "roster.get", id: 900, since: f.head.version })).t).toBe("roster.chain");
  expect(await rowsWritten(f.ring)).toEqual(before);
  // Idle past the auth deadline's timer (real time).
  await new Promise(r => setTimeout(r, 2500));
  expect(await rowsWritten(f.ring)).toEqual(before);
  // A known member comes back (the Relay has its chain: nothing is staged): no row.
  await d.close();
  const closedAt = await rowsWritten(f.ring);
  // Its socket's end is one presence row at most.
  expect(closedAt.total - before.total).toBeLessThanOrEqual(1);
  const again = await f.connect(f.d);
  again.send({ t: "env", to: f.b.signKey, payload });
  await b.until(r => r.t === "env");
  expect(await rowsWritten(f.ring)).toEqual(closedAt);
});
test("a socket that never authenticates writes no row, and its deadline still closes it", async () => {
  const k = new Keys(seed++), ring = new TestChain(k, url).ringId;
  const s = new Socket(ring);
  await s.ready();
  expect((await rowsWritten(ring)).total).toBe(0);
  s.send({ t: "nonsense" });
  await closed(s);
  expect((await rowsWritten(ring)).total).toBe(0);
});
test("a hosted Relay that lost its keys serves nothing", async () => {
  const at = async (vars: Record<string, string>) => {
    const port = await new Promise<number>(ok => { const s = createServer(); s.listen(0, "127.0.0.1", () => { const p = (s.address() as { port: number }).port; s.close(() => ok(p)); }); });
    const data = mkdtempSync(`${dir}/hosted-`);
    const { HOSTED: _h, GATEWAY_PUBLIC_KEYS: _k, ...env } = process.env;
    const p = spawn(workerdBin, ["serve", "workerd/config.test.capnp", "--experimental", `--socket-addr=http=127.0.0.1:${port}`, `--directory-path=disk=${data}`], { stdio: "ignore", env: { ...env, ...vars } });
    try {
      for (let i = 0; i < 200; i++) {
        const r = await fetch(`http://127.0.0.1:${port}/healthz`).catch(() => null);
        if (r) return { health: r.status, ring: (await fetch(`http://127.0.0.1:${port}/v1/ring/${new TestChain(new Keys(seed++), url).ringId}`)).status };
        await new Promise(r => setTimeout(r, 50));
      }
      throw Error("local workerd failed to start");
    } finally {
      p.kill();
      await new Promise(r => p.once("exit", r));
    }
  };
  expect(await at({ HOSTED: "1" })).toEqual({ health: 500, ring: 500 });
  expect(await at({})).toEqual({ health: 200, ring: 426 });
});
