// The Ring's Relay logic with fake sockets and a fake clock: what the contract suite cannot
// reach deterministically (a deadline passing during verification, wake-up reconciliation,
// quota write-behind, day rollover).

import { describe, expect, it, vi } from "vitest";
import { encode } from "../../src/b64.ts";
import type { Config } from "../../src/config.ts";
import { type Authed, OPEN } from "../../src/core.ts";
import { verifyStrict } from "../../src/ed25519.ts";
import { CLOSE, PING, rosterChain } from "../../src/wire.ts";
import { readMessage, type ProposalHandle } from "../../src/proposal.ts";
import { eid, Keys, memberOf, TestChain, tokenHash } from "../helpers.ts";
import { auth, type FakeSock, ORIGIN, PAIR_DEFAULTS, ring3, World } from "../ring-world.ts";
import { VERIFY_WINDOW } from "../../src/roster.ts";
import { importEntitlementSigner, signEntitlement, type Tier } from "../../src/gateway/entitlement.ts";
import { importGatewayKeys } from "../../src/entitlement.ts";

describe("handshake", () => {
  it("authenticates, staging the chain across frames", async () => {
    const { desktop, c, w } = ring3();
    const s = await w.open();
    expect(s.frames()[0]).toMatchObject({ t: "challenge", v: 1, rosterVersion: 0, caps: ["foreground"] });
    const nonce = (s.frames()[0] as { nonce: string }).nonce;
    // Pipelined, as a client would: no await between the frames.
    const jobs = [w.send(s, { t: "auth.chain", rosters: [c.tokens[0]] }), w.send(s, { t: "auth.chain", rosters: [c.tokens[1]] }), w.send(s, auth(desktop, w.ring, nonce))];
    await Promise.all(jobs);
    expect(s.last()).toMatchObject({ t: "welcome", you: desktop.signKey, rosterVersion: 2 });
    expect(w.kv.get("head")).toBe(2);
    expect([...w.kv.m.keys()].filter((k) => k.startsWith("stage"))).toEqual([]);
  });

  it("commits nothing when the deadline passes during verification", async () => {
    const { desktop, c, w } = ring3();
    const s = await w.open();
    const nonce = (s.frames()[0] as { nonce: string }).nonce;
    await w.send(s, { t: "auth.chain", rosters: c.tokens });
    w.verify = async (k, m, sig) => {
      w.clock += 5000; // the auth deadline passes while the signature is checked
      return verifyStrict(k, m, sig);
    };
    await w.send(s, auth(desktop, w.ring, nonce));
    expect(s.frames().map((f) => f.t)).toEqual(["challenge", "error"]);
    expect(s.last()).toEqual({ t: "error", code: "auth_timeout" });
    expect(s.closedWith).toBe(CLOSE.AUTH_TIMEOUT);
    expect(w.kv.get("head")).toBeUndefined();
    expect([...w.kv.m.keys()].filter((k) => k.startsWith("stage"))).toEqual([]);
  });

  it("drops a staged frame that arrives after the deadline", async () => {
    const { c, w } = ring3();
    const s = await w.open();
    w.clock += 3000;
    await w.send(s, { t: "auth.chain", rosters: c.tokens });
    expect(s.last()).toEqual({ t: "error", code: "auth_timeout" });
    expect([...w.kv.m.keys()].filter((k) => k.startsWith("stage"))).toEqual([]);
  });

  it("times out at the alarm and sweeps stale chunks", async () => {
    const { c, w } = ring3();
    const s = await w.open();
    await w.send(s, { t: "auth.chain", rosters: [c.tokens[0]] });
    expect(w.alarms.at(-1)).toBe(w.clock + 3000);
    w.clock += 3000;
    w.core.alarm();
    expect(s.last()).toEqual({ t: "error", code: "auth_timeout" });
    expect(s.closedWith).toBe(CLOSE.AUTH_TIMEOUT);
    expect([...w.kv.m.keys()].filter((k) => k.startsWith("stage"))).toEqual([]);
    // Chunks left behind (a socket that vanished without a close) are swept after the TTL.
    w.kv.put("stage/lost/00000000", { at: w.clock, data: '["x"]' });
    w.kv.put("stagecid:lost", w.clock);
    w.core.alarm();
    expect(w.alarms.at(-1)).toBe(w.clock + 4000);
    w.clock += 4000;
    // Those of a newer candidate stay.
    w.kv.put("stage/new/00000000", { at: w.clock, data: '["y"]' });
    w.kv.put("stagecid:new", w.clock);
    w.core.alarm();
    expect([...w.kv.m.keys()].filter((k) => k.startsWith("stage")).sort()).toEqual(["stage/new/00000000", "stagecid:new"]);
  });

  it("refuses an empty auth.chain, a frame other than auth before auth, and a bad signature", async () => {
    const { desktop, c, w } = ring3();
    const a = await w.open();
    await w.send(a, { t: "auth.chain", rosters: [] });
    expect([a.last(), a.closedWith]).toEqual([{ t: "error", code: "bad_request" }, CLOSE.BAD_REQUEST]);
    const b = await w.open();
    await w.send(b, { t: "roster.get", id: 1, since: 0 });
    expect([b.last(), b.closedWith]).toEqual([{ t: "error", code: "bad_request" }, CLOSE.BAD_REQUEST]);
    const d = await w.open();
    await w.send(d, { t: "auth.chain", rosters: c.tokens });
    await w.send(d, auth(desktop, w.ring, "wrong-nonce"));
    expect([d.last(), d.closedWith]).toEqual([{ t: "error", code: "bad_signature" }, CLOSE.BAD_SIGNATURE]);
    expect(w.logs.some((l) => l.includes(`expects the origin ${ORIGIN}`))).toBe(true);
    expect(w.kv.get("head")).toBeUndefined();
  });
});

describe("presence and generations", () => {
  it("replaces, ignores the stale goodbye, and keeps generations across removal", async () => {
    const { desktop, daemon, mobile, c, w } = ring3();
    const a = await w.login(c, desktop);
    const old = await w.login(c, daemon, false);
    const gen1 = (old.att() as Authed).gen;
    const now = await w.login(c, daemon, false);
    expect((now.att() as Authed).gen).toBeGreaterThan(gen1);
    expect(old.frames().slice(-1)).toEqual([{ t: "error", code: "replaced" }]);
    expect(old.closedWith).toBe(CLOSE.REPLACED);
    // The replaced socket's late goodbye and close change nothing.
    await w.send(old, { t: "bye", reason: "quit" });
    w.core.closed(old);
    expect(w.presence(daemon)).toMatchObject({ online: true, lastReason: null });
    expect(w.core.index.get(daemon.signKey)!.gen).toBe((now.att() as Authed).gen);
    // A goodbye from the current socket.
    await w.send(now, { t: "bye", reason: "upgrade" });
    expect(w.presence(daemon)).toMatchObject({ online: false, lastReason: "upgrade" });
    expect(now.closedWith).toBe(CLOSE.NORMAL);
    w.core.closed(now);
    expect(w.presence(daemon)!.lastReason).toBe("upgrade");
    expect(w.stored(daemon)).toEqual({ lastSeen: Math.floor(w.clock / 1000), lastReason: "upgrade" });
    // Removal forgets presence.
    const m = await w.login(c, mobile, false);
    const v3 = c.remove(mobile);
    await w.send(a, { t: "roster.put", id: 1, roster: v3 });
    expect(a.frames().some((f) => f.t === "ok" && f.id === 1)).toBe(true);
    expect(m.frames().slice(-2)).toEqual([{ t: "roster", roster: v3 }, { t: "error", code: "removed" }]);
    expect(m.closedWith).toBe(CLOSE.REMOVED);
    expect(w.presence(mobile)).toEqual({ signKey: mobile.signKey, online: false, lastSeen: null, lastReason: null });
    expect(w.stored(mobile)).toBeUndefined();
    // A generation is never stored, and never given twice.
    expect([...w.kv.m.keys()].filter((k) => k.startsWith("gen:"))).toEqual([]);
    const again = await w.login(c, daemon, false);
    expect((again.att() as Authed).gen).toBeGreaterThan((now.att() as Authed).gen);
  });

  it("on wake: rebuilds the index from live sockets; a member without one was last seen when storage says", async () => {
    const { desktop, daemon, mobile, c, w } = ring3();
    const a = await w.login(c, desktop);
    const d = await w.login(c, daemon, false);
    const m = await w.login(c, mobile, false);
    // A replaced socket whose close handshake is incomplete, then a wake.
    const d2 = await w.login(c, daemon, false);
    expect(d.closedWith).toBe(CLOSE.REPLACED);
    d.readyState = OPEN; // the runtime still reports it open
    m.readyState = 3; // the mobile's socket vanished without a close event (a restart)
    const writes = w.kv.writes;
    w.fresh();
    w.core.init();
    expect([...w.core.index.keys()].sort()).toEqual([desktop.signKey, daemon.signKey].sort());
    expect(w.core.index.get(daemon.signKey)!.ws).toBe(d2);
    expect(w.presence(daemon)).toMatchObject({ online: true });
    expect(w.presence(mobile)).toMatchObject({ online: false, lastReason: "dropped", lastSeen: Math.floor(w.clock / 1000) });
    // The wake itself wrote nothing.
    expect(w.kv.writes).toBe(writes);
    // Envelopes still route to the new socket, not the replaced one.
    await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect(d2.last()).toEqual({ t: "env", from: desktop.signKey, payload: "aGk" });
  });
});

describe("storage rows written", () => {
  // Hosted settings: a quota, and the adapter's timer for deadlines before auth.
  function hosted() {
    const r = ring3();
    const w = new World(r.c.ringId, { ...PAIR_DEFAULTS, origin: null, keys: null, authTimeoutMs: 3000, quota: 1_000_000 });
    const timers: number[] = [];
    w.host.setTimer = (at) => timers.push(at);
    return { ...r, w, timers };
  }

  it("writes nothing to connect a known member, to relay, or to idle; one row when a socket ends", async () => {
    const { desktop, daemon, c, w, timers } = hosted();
    const a = await w.login(c, desktop);
    let d = await w.login(c, daemon, false);
    // The Ring exists now. From here on, the steady state.
    w.clock += 3600_000;
    let writes = w.kv.writes;
    let alarms = w.alarms.length;
    for (let i = 0; i < 500; i++) {
      await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
      await w.send(d, { t: "env", to: desktop.signKey, payload: "aGk" });
    }
    await w.send(a, { t: "roster.get", id: 1, since: 0 });
    expect(d.frames().filter((f) => f.t === "env").length).toBe(500);
    expect([w.kv.writes - writes, w.alarms.length - alarms]).toEqual([0, 0]);
    // A wake and an alarm with nothing due ask for no further alarm.
    w.fresh();
    w.core.alarm();
    await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect([w.kv.writes - writes, w.alarms.length - alarms]).toEqual([0, 0]);
    alarms = w.alarms.length;
    // The socket drops: its presence record, and its 500 counted frames.
    w.core.closed(d);
    expect(w.kv.writes - writes).toBe(2);
    expect(w.stored(daemon)).toEqual({ lastSeen: Math.floor(w.clock / 1000), lastReason: "dropped" });
    expect(w.kv.get("quota:20260101")).toMatchObject({ base: 500 });
    // It comes back, and drops again within ten minutes, twenty times: nothing more.
    writes = w.kv.writes;
    const t = timers.length;
    for (let i = 0; i < 20; i++) {
      w.clock += 5000;
      d = await w.login(c, daemon, false);
      await w.send(d, { t: "env", to: desktop.signKey, payload: "aGk" });
      w.core.closed(d);
    }
    expect([w.kv.writes - writes, w.alarms.length - alarms], JSON.stringify([...w.kv.log.slice(-6)])).toEqual([0, 0]);
    // Each connect's auth deadline was a timer.
    expect(timers.length - t).toBeGreaterThanOrEqual(20);
    // A goodbye is always stored: its reason is the member's state.
    d = await w.login(c, daemon, false);
    await w.send(d, { t: "bye", reason: "quit" });
    expect(w.kv.writes - writes).toBe(1);
    expect(w.stored(daemon)).toMatchObject({ lastReason: "quit" });
    // And a drop after a goodbye is news again.
    d = await w.login(c, daemon, false);
    w.core.closed(d);
    expect(w.kv.writes - writes).toBe(2);
  });

  it("a close that wakes the object is still the member's end, told to the others, and its frames are counted once", async () => {
    const { desktop, daemon, c, w } = hosted();
    const a = await w.login(c, desktop);
    let d = await w.login(c, daemon, false);
    await w.send(d, { t: "bye", reason: "quit" });
    w.core.closed(d);
    w.clock += 60_000;
    d = await w.login(c, daemon, false);
    for (let i = 0; i < 100; i++) await w.send(d, { t: "env", to: desktop.signKey, payload: "aGk" });
    // Hibernation, then the socket drops: the runtime reports it closed before the object sees it.
    w.clock += 60_000;
    w.fresh();
    d.readyState = 3;
    a.sent = [];
    w.core.closed(d);
    expect(w.presence(daemon)).toEqual({ signKey: daemon.signKey, online: false, lastSeen: Math.floor(w.clock / 1000), lastReason: "dropped" });
    expect(w.stored(daemon)).toMatchObject({ lastReason: "dropped" });
    expect(a.frames()).toEqual([{ t: "presence", signKey: daemon.signKey, online: false, lastSeen: Math.floor(w.clock / 1000), lastReason: "dropped" }]);
    expect(w.core.quota()).toMatchObject({ base: 100, open: 0 });
    w.core.closed(d);
    expect(w.core.quota()).toMatchObject({ base: 100, open: 0 });
  });

  it("checkpoints the whole count every 4096 frames, so a restart loses fewer", async () => {
    const { desktop, daemon, c, w } = hosted();
    const a = await w.login(c, desktop);
    await w.login(c, daemon, false);
    const writes = w.kv.writes;
    for (let i = 0; i < 4095; i++) await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect(w.kv.writes - writes).toBe(0);
    await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect(w.kv.writes - writes).toBe(1);
    expect(w.kv.get("quota:20260101")).toEqual({ base: 0, total: 4096 });
    for (let i = 0; i < 10; i++) await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    // A restart: the sockets are gone without a close.
    for (const s of w.socks) s.readyState = 3;
    w.fresh();
    expect(w.core.quota()).toMatchObject({ base: 4096, open: 0 });
    // A wake with the sockets still there counts their attachments, not the checkpoint twice.
    for (const s of w.socks) s.readyState = OPEN;
    w.fresh();
    expect(w.core.quota()).toMatchObject({ base: 0, open: 4106 });
  });

  it("counts a checkpointed socket once when its close wakes the object, and a socket open across midnight once per day", async () => {
    const { desktop, daemon, c, w } = hosted();
    const a = await w.login(c, desktop);
    const d = await w.login(c, daemon, false);
    for (let i = 0; i < 4100; i++) await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect(w.kv.get("quota:20260101")).toEqual({ base: 0, total: 4096 });
    // Hibernation; the close wakes the object, and sockets() no longer lists the socket.
    w.fresh();
    a.readyState = 3;
    w.core.closed(a);
    expect(w.core.quota()).toMatchObject({ base: 4100, open: 0, lost: 0 });
    expect(w.kv.get("quota:20260101")).toEqual({ base: 4100, total: 4100 });
    // The same socket yesterday and today.
    for (let i = 0; i < 100; i++) await w.send(d, { t: "env", to: desktop.signKey, payload: "aGk" });
    w.clock += 24 * 3600 * 1000;
    await w.send(d, { t: "env", to: desktop.signKey, payload: "aGk" });
    expect(w.core.quota()).toMatchObject({ day: "20260102", base: 0, open: 1 });
    w.core.closed(d);
    expect(w.core.quota()).toMatchObject({ base: 1, open: 0 });
  });

  it("writes nothing for sockets that never authenticate, whatever Ring they ask for", async () => {
    const { w, timers } = hosted();
    const s = await w.open();
    await w.send(s, { t: "nonsense" });
    expect(s.closedWith).toBe(CLOSE.BAD_REQUEST);
    const idle = await w.open();
    w.clock += 3000;
    w.core.alarm(); // the timer
    expect(idle.closedWith).toBe(CLOSE.AUTH_TIMEOUT);
    expect([w.kv.writes, w.alarms.length, timers.length > 0]).toEqual([0, 0, true]);
  });

  it("stores a foreground lease's renewal as an alarm, and nothing else", async () => {
    const { desktop, mobile, c, w } = hosted();
    await w.login(c, desktop);
    const m = await w.login(c, mobile, false);
    const writes = w.kv.writes;
    await w.send(m, { t: "state", foreground: true });
    expect(w.alarms.at(-1)).toBe(w.clock + 50_000);
    const alarms = w.alarms.length;
    for (let i = 0; i < 100; i++) await w.send(m, { t: "env", to: desktop.signKey, payload: "aGk" });
    expect([w.kv.writes - writes, w.alarms.length - alarms]).toEqual([0, 0]);
  });
});

describe("quota", () => {
  it("counts in the attachment and stores at close, refuses over the limit, closes after 32 refusals, rolls over at midnight UTC", async () => {
    const { desktop, c } = ring3();
    const ww = new World(c.ringId, { ...PAIR_DEFAULTS, origin: null, keys: null, authTimeoutMs: 3000, quota: 100 });
    const a = await ww.login(c, desktop);
    const get = (id: number) => ({ t: "roster.get", id, since: 2 });
    const writes = ww.kv.writes;
    const alarms = ww.alarms.length;
    for (let i = 0; i < 64; i++) await ww.send(a, get(i));
    const day = "quota:20260101";
    // Counted in the socket's attachment: no storage write and no alarm for a frame.
    expect(a.att()).toMatchObject({ qd: "20260101", qn: 64 });
    expect([ww.kv.writes, ww.alarms.length, ww.kv.get(day)]).toEqual([writes, alarms, undefined]);
    await ww.send(a, PING); // never counted (it never arrives on a Worker)
    await ww.send(a, get(64));
    // A wake counts the open sockets again from their attachments.
    ww.fresh();
    expect(ww.core.quota()).toMatchObject({ base: 0, open: 65 });
    for (let i = 65; i < 100; i++) await ww.send(a, get(i));
    a.sent = [];
    await ww.send(a, { t: "env", to: new Keys(3).signKey, payload: "aGk" });
    expect(a.last()).toEqual({ t: "error", code: "quota", to: new Keys(3).signKey });
    // Refusals in a row, kept in the attachment; the 32nd closes.
    for (let i = 1; i < 31; i++) {
      if (i === 15) ww.fresh(); // a wake does not start the row again
      await ww.send(a, get(1000 + i));
    }
    expect(a.att()).toMatchObject({ qr: 31 });
    expect(a.closedWith).toBeNull();
    await ww.send(a, get(2000));
    expect(a.last()).toEqual({ t: "error", code: "quota", id: 2000 });
    expect(a.closedWith).toBe(CLOSE.QUOTA);
    // The closed socket's frames are in storage now, and in no attachment.
    expect([ww.kv.get(day), (a.att() as Authed).qn]).toEqual([{ base: 100, total: 100 }, 0]);
    ww.core.closed(a);
    expect(ww.core.quota()).toMatchObject({ base: 100, open: 0 });
    // A goodbye is never refused.
    const d = await ww.login(c, new Keys(3), false);
    await ww.send(d, { t: "bye", reason: "quit" });
    expect(d.closedWith).toBe(CLOSE.NORMAL);
    expect(ww.kv.get(`presence:${new Keys(3).signKey}`)).toMatchObject({ lastReason: "quit" });
    // Next UTC day: a fresh count, and the old key is deleted.
    ww.clock += 24 * 3600 * 1000;
    const b = await ww.login(c, desktop, false);
    await ww.send(b, get(1));
    expect(b.last()).toMatchObject({ t: "roster.chain", id: 1 });
    expect(ww.kv.get(day)).toBeUndefined();
  });

  it("names the frame that it refuses, so that its sender need not wait for an answer", async () => {
    const { desktop, daemon, c } = ring3();
    const w = new World(c.ringId, { ...withGateway(), quota: 2 });
    const d = await w.login(c, daemon);
    await w.send(d, ' {"t":"ping"}'); // counted: only the exact ping is not
    expect(d.last()).toEqual({ t: "pong" });
    await w.send(d, { t: "push", id: 9, blob: "opb1.k1.AAAA", sealedPayload: "AAAA", collapseId: "c" }); // counted too
    await settle(w);
    expect(d.last()).toEqual({ t: "ok", id: 9 });
    const b32 = eid(1);
    const frames: Record<string, unknown>[] = [
      { t: "roster.put", roster: c.tokens[1] },
      { t: "roster.get", since: 0 },
      { t: "entitlement.put", token: "oet1.a.b" },
      { t: "push", blob: "opb1.k1.AAAA", sealedPayload: "AAAA", collapseId: "c" },
      { t: "proposal.create", operation: b32, head: b32, guest: desktop.signKey, context: b32, expiresAt: 1, proposal: "{}" },
      { t: "proposal.cancel", grant: b32 },
    ];
    for (const [id, f] of frames.entries()) {
      await w.send(d, { ...f, id });
      expect(d.last(), String(f.t)).toEqual({ t: "error", code: "quota", id });
    }
    expect(w.requests.length).toBe(1);
  });
});

describe("entitlement slot (section 12)", () => {
  async function hosted() {
    const { desktop, daemon, c } = ring3();
    const seed = crypto.getRandomValues(new Uint8Array(32));
    const pkcs8 = new Uint8Array([...Buffer.from("302e020100300506032b657004220420", "hex"), ...seed]);
    const priv = await crypto.subtle.importKey("pkcs8", pkcs8, { name: "Ed25519" }, true, ["sign"]);
    const jwk = await crypto.subtle.exportKey("jwk", priv);
    const signer = await importEntitlementSigner(jwk);
    const keys = await importGatewayKeys(jwk.x!);
    const w = new World(c.ringId, { ...PAIR_DEFAULTS, origin: null, keys, authTimeoutMs: 3000, quota: null });
    const nowS = Math.floor(w.clock / 1000);
    const token = (tier: Tier, ttlS: number, ref = "p") =>
      signEntitlement(signer, { ringId: c.ringId, tier, purchaseRef: ref, issuedAt: nowS, expiresAt: nowS + ttlS });
    const a = await w.login(c, desktop);
    const d = await w.login(c, daemon, false);
    const stored = () => (w.kv.get("entitlement") as { token: string } | undefined)?.token;
    return { w, a, d, token, stored };
  }

  it("keeps a still-valid better token: a worse put is acknowledged, not stored, not broadcast", async () => {
    const { w, a, d, token, stored } = await hosted();
    const h1 = await token("hosted", 3600);
    await w.send(a, { t: "entitlement.put", id: 1, token: h1 });
    expect(a.last()).toEqual({ t: "ok", id: 1 });
    expect(d.last()).toEqual({ t: "entitlement", token: h1 });
    for (const [id, worse] of [[2, await token("push", 7200)], [3, await token("hosted", 1800)], [4, await token("hosted", 3600, "other")]] as const) {
      d.sent = [];
      await w.send(a, { t: "entitlement.put", id, token: worse });
      expect(a.last()).toEqual({ t: "ok", id });
      expect(d.sent).toEqual([]);
      expect(stored()).toBe(h1);
    }
    const h2 = await token("hosted", 7200);
    await w.send(a, { t: "entitlement.put", id: 5, token: h2 });
    expect(a.last()).toEqual({ t: "ok", id: 5 });
    expect(d.last()).toEqual({ t: "entitlement", token: h2 });
    expect(stored()).toBe(h2);
    // Once the stored token has expired, any valid token replaces it, a Push one included.
    w.clock += 7200 * 1000;
    const p = await token("push", 7200 + 3600);
    await w.send(a, { t: "entitlement.put", id: 6, token: p });
    expect(d.last()).toEqual({ t: "entitlement", token: p, limited: true });
    expect(stored()).toBe(p);
  });

  it("refuses a put that expires between its verification and the decision, and keeps the slot", async () => {
    const { w, a, d, token, stored } = await hosted();
    const p = await token("push", 3600);
    await w.send(a, { t: "entitlement.put", id: 1, token: p });
    const h = await token("hosted", 10);
    const real = crypto.subtle.verify.bind(crypto.subtle);
    const spy = vi.spyOn(crypto.subtle, "verify").mockImplementation(async (...args: Parameters<SubtleCrypto["verify"]>) => {
      const ok = await real(...args);
      w.clock += 10_000; // the token's expiresAt passes while its signature is checked
      return ok;
    });
    try {
      d.sent = [];
      await w.send(a, { t: "entitlement.put", id: 2, token: h });
    } finally {
      spy.mockRestore();
    }
    expect(a.last()).toEqual({ t: "error", code: "entitlement_invalid", id: 2, detail: "expired" });
    expect(d.sent).toEqual([]);
    expect(stored()).toBe(p);
  });

  it("stores the better of two puts verified together, in either arrival order", async () => {
    for (const order of [0, 1]) {
      const { w, a, d, token, stored } = await hosted();
      const better = await token("hosted", 3600);
      const worse = await token("push", 7200);
      const [x, y] = order === 0 ? [better, worse] : [worse, better];
      await Promise.all([w.send(a, { t: "entitlement.put", id: 1, token: x }), w.send(d, { t: "entitlement.put", id: 2, token: y })]);
      expect(a.frames().find((f) => f.id === 1)).toEqual({ t: "ok", id: 1 });
      expect(d.frames().find((f) => f.id === 2)).toEqual({ t: "ok", id: 2 });
      expect(stored(), `order ${order}`).toBe(better);
    }
  });

  it("a Relay that is not Hosted keeps the latest well-formed put", async () => {
    const { desktop, c } = ring3();
    const w = new World(c.ringId);
    const a = await w.login(c, desktop);
    const sig = encode(new Uint8Array(64));
    for (const [id, t] of [[1, `oet1.eyJhIjoxfQ.${sig}`], [2, `oet1.e30.${sig}`]] as const) {
      await w.send(a, { t: "entitlement.put", id, token: t });
      expect(a.frames().slice(-2)).toEqual([{ t: "entitlement", token: t }, { t: "ok", id }]);
      expect((w.kv.get("entitlement") as { token: string }).token).toBe(t);
    }
  });
});

describe("backlog and fairness", () => {
  it("routes envelopes and times out another socket while one socket's verification is pending", async () => {
    const { desktop, daemon, mobile, c, w } = ring3();
    const a = await w.login(c, desktop);
    const d = await w.login(c, daemon, false);
    // The Mobile's auth signature check hangs.
    let release!: (ok: boolean) => void;
    const held = new Promise<boolean>((r) => (release = r));
    w.verify = async (k, m, sig) => (k === mobile.signKey ? held : verifyStrict(k, m, sig));
    const m = await w.open();
    const mNonce = (m.frames()[0] as { nonce: string }).nonce;
    const pending = w.send(m, auth(mobile, w.ring, mNonce));
    const late = await w.open();
    // Another member routes envelopes meanwhile …
    await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect(d.last()).toEqual({ t: "env", from: desktop.signKey, payload: "aGk" });
    // … and a third socket's auth deadline is enforced on time by the alarm.
    w.clock += 3000;
    w.core.alarm();
    expect(late.last()).toEqual({ t: "error", code: "auth_timeout" });
    expect(late.closedWith).toBe(CLOSE.AUTH_TIMEOUT);
    // The Mobile's deadline passed too: when its check returns, nothing is committed.
    release(true);
    await pending;
    expect(m.closedWith).toBe(CLOSE.AUTH_TIMEOUT);
    expect(w.stored(mobile)).toBeUndefined();
  });

  it("bounds a socket's queue, refuses oversize and binary frames before queueing, and drops queued work on close", async () => {
    const { desktop, daemon, c, w } = ring3();
    const a = await w.login(c, desktop);
    let release!: (ok: boolean) => void;
    const held = new Promise<boolean>((r) => (release = r));
    let calls = 0;
    w.verify = async (k, m, sig) => {
      calls++;
      return k === daemon.signKey ? held : verifyStrict(k, m, sig);
    };
    const d = await w.open();
    const nonce = (d.frames()[0] as { nonce: string }).nonce;
    const jobs = [w.send(d, auth(daemon, w.ring, nonce))];
    for (let i = 1; i < 64; i++) jobs.push(w.send(d, PING));
    expect(w.core.backlog.events).toBe(64);
    jobs.push(w.send(d, PING)); // the 65th
    expect(d.last()).toEqual({ t: "error", code: "too_large" });
    expect(d.closedWith).toBe(CLOSE.BAD_REQUEST);
    // The queued messages are released at once; the running auth stays accounted until it settles.
    expect(w.core.backlog.events).toBe(1);
    release(true);
    await Promise.all(jobs);
    expect(w.core.backlog).toEqual({ events: 0, bytes: 0, pre: 0 });
    expect(w.stored(daemon)).toBeUndefined(); // the auth was cancelled with the socket
    // An oversize frame is refused before any parse or queue.
    calls = 0;
    await w.send(a, "x".repeat(1024 * 1024 + 1));
    expect([a.last(), a.closedWith]).toEqual([{ t: "error", code: "too_large" }, CLOSE.TOO_LARGE]);
    expect(calls).toBe(0);
  });

  it("keeps half the Ring's budget for members: pre-auth sockets saturating it cannot stop an env or a bye", async () => {
    const { desktop, daemon, mobile, c, w } = ring3();
    const a = await w.login(c, desktop);
    const d = await w.login(c, daemon, false);
    const m = await w.login(c, mobile, false);
    w.verify = (k, msg, sig) => (k === desktop.signKey ? new Promise<boolean>(() => {}) : verifyStrict(k, msg, sig)); // candidates never verify
    const v3 = c.touch(); // not committed: verifying it hangs
    const socks: FakeSock[] = [];
    for (let i = 0; i < 9; i++) {
      const s = await w.open();
      socks.push(s);
      void w.send(s, { t: "auth.chain", rosters: [v3] });
      for (let j = 1; j < 64; j++) void w.send(s, '{"t": "ping"}');
    }
    // Eight sockets of 64 fill the pre-auth budget; the ninth is the one refused.
    expect(w.core.backlog.pre).toBe(512);
    expect(socks[8]!.last()).toEqual({ t: "error", code: "too_large" });
    expect(socks[8]!.closedWith).toBe(CLOSE.BAD_REQUEST);
    for (const s of socks.slice(0, 8)) expect(s.closedWith).toBeNull();
    // Members are unaffected.
    await w.send(a, { t: "env", to: daemon.signKey, payload: "aGk" });
    expect(d.last()).toEqual({ t: "env", from: desktop.signKey, payload: "aGk" });
    await w.send(m, { t: "bye", reason: "quit" });
    expect(m.closedWith).toBe(CLOSE.NORMAL);
    expect(w.presence(mobile)).toMatchObject({ online: false, lastReason: "quit" });
    for (const s of socks) w.core.closed(s);
    expect(w.core.backlog.events).toBe(8); // only the running (hung) verifications remain
  });

  it("cancels a closed socket's later verification windows, and others' verifications proceed", async () => {
    const { desktop, daemon, c, w } = ring3();
    await w.login(c, desktop);
    const extra = [c.touch(), c.touch(), c.touch(), c.touch(), c.touch(), c.touch()];
    const held: (() => void)[] = [];
    let candidateCalls = 0;
    w.verify = async (k, msg, sig) => {
      if (k !== desktop.signKey) return verifyStrict(k, msg, sig);
      candidateCalls++;
      await new Promise<void>((r) => held.push(r));
      return verifyStrict(k, msg, sig);
    };
    const x = await w.open();
    const xJob = w.send(x, { t: "auth.chain", rosters: extra });
    for (let i = 0; i < 10; i++) void w.send(x, '{"t": "ping"}');
    await new Promise((r) => setTimeout(r, 10));
    expect(candidateCalls).toBe(2); // the first window holds both slots
    // The Daemon's auth waits for a slot.
    const y = await w.open();
    const yNonce = (y.frames()[0] as { nonce: string }).nonce;
    const yJob = w.send(y, auth(daemon, w.ring, yNonce));
    await new Promise((r) => setTimeout(r, 10));
    expect(y.frames().length).toBe(1);
    w.core.closed(x);
    expect(w.core.backlog.events).toBe(2); // x's running auth.chain and y's auth
    for (const r of held.splice(0)) r();
    await xJob;
    await yJob;
    expect(candidateCalls).toBe(2); // x's later windows were never verified
    expect(y.last()).toMatchObject({ t: "welcome", you: daemon.signKey });
    expect(w.core.backlog).toEqual({ events: 0, bytes: 0, pre: 0 });
  });

  it("keeps a goodbye received behind pending work when the socket closes", async () => {
    const { desktop, daemon, c, w } = ring3();
    await w.login(c, desktop);
    const d = await w.login(c, daemon, false);
    w.verify = (k, msg, sig) => (k === desktop.signKey ? new Promise<boolean>(() => {}) : verifyStrict(k, msg, sig));
    const v3 = c.touch();
    void w.send(d, { t: "roster.put", id: 1, roster: v3 }); // its verification never returns
    void w.send(d, { t: "bye", reason: "upgrade" });
    w.core.closed(d);
    expect(w.presence(daemon)).toMatchObject({ online: false, lastReason: "upgrade" });
  });
});

describe("candidate limits and caches", () => {
  it("never verifies an over-cap candidate, nor anything after a bad token", async () => {
    const { desktop, c, w } = ring3();
    let calls = 0;
    w.verify = async () => true; // 4096 tokens under the cap
    const s = await w.open();
    for (let i = 0; i < 16; i++) await w.send(s, { t: "auth.chain", rosters: Array.from({ length: 256 }, () => c.tokens[0]) });
    expect(s.closedWith).toBeNull();
    w.verify = async (k, m, sig) => {
      calls++;
      return verifyStrict(k, m, sig);
    };
    await w.send(s, { t: "auth.chain", rosters: [c.tokens[0], c.tokens[1]] }); // version 4097 and 4098
    expect(s.last()).toEqual({ t: "error", code: "roster_invalid", detail: "too_large" });
    expect(calls).toBe(0);
    const t = await w.open();
    await w.send(t, { t: "auth.chain", rosters: ["oro1.bad", c.tokens[0], c.tokens[1]] });
    expect(t.last()).toEqual({ t: "error", code: "roster_invalid", detail: "malformed" });
    expect(calls).toBe(0);
    // A bad signature on the first token: verification stops at the end of its window.
    const [h, p] = c.tokens[0]!.split(".").slice(0, 2);
    const forged = `${h}.${p}.${c.tokens[1]!.split(".")[2]}`;
    const u = await w.open();
    await w.send(u, { t: "auth.chain", rosters: [forged, c.tokens[1], c.tokens[1], c.tokens[1], c.tokens[1]] });
    expect(u.last()).toEqual({ t: "error", code: "roster_invalid", detail: "bad_signature" });
    // One more than the window's tokens: the second one carries a consent.
    expect(calls).toBeLessThanOrEqual(VERIFY_WINDOW + 1);
    void desktop;
  });

  it("keeps only the committed chain in the roster cache, and bounds the key cache", async () => {
    const { desktop, daemon, c, w } = ring3();
    // A failed auth leaves its candidate out of the cache.
    const s = await w.open();
    await w.send(s, { t: "auth.chain", rosters: c.tokens });
    await w.send(s, auth(daemon, w.ring, "wrong"));
    expect(s.last()).toEqual({ t: "error", code: "bad_signature" });
    expect(w.core.rosters.size).toBe(0);
    await w.login(c, desktop);
    expect(w.core.rosters.size).toBe(2);
    // Keys of the wrong length are never looked up or kept; distinct keys are bounded.
    const ed = w.core.ed;
    const before = ed.keys.size;
    expect(ed.isSignKey("x".repeat(100_000))).toBe(false);
    expect(ed.isSignKey(desktop.signKey + "A")).toBe(false);
    expect(ed.isSignKey("A".repeat(42))).toBe(false);
    expect(ed.keys.size).toBe(before);
    for (let i = 0; i < 5000; i++) ed.isSignKey(encode(Uint8Array.from({ length: 32 }, (_, j) => (i >> (j % 2 ? 8 : 0)) & 0xff)));
    expect(ed.keys.size).toBe(4096);
  });

  it("bounds the roster cache by token bytes", async () => {
    const { RosterCache, SignedRoster } = await import("../../src/roster.ts");
    const cache = new RosterCache(1000);
    const c = new TestChain(new Keys(1));
    const r = c.rosters[0]!;
    for (let i = 0; i < 10; i++) cache.add(new SignedRoster("t".repeat(300) + i, r));
    expect(cache.bytes).toBeLessThanOrEqual(1000);
    expect(cache.size).toBe(3);
    expect(cache.get("t".repeat(300) + 9)).toBeDefined();
    expect(cache.get("t".repeat(300) + 0)).toBeUndefined();
  });
});

describe("roster.chain paging", () => {
  it("fills pages up to 1 MiB exactly, for any id, and reconstructs the chain", async () => {
    const desktop = new Keys(1);
    // 31 computers, so that every version is large; the retired ids and the spare Daemon vary its length.
    const more = Array.from({ length: 30 }, (_, i): [Keys, Keys] => [new Keys(10 + i), new Keys(50 + i)]);
    const c = new TestChain(desktop, ORIGIN, new Keys(3), more);
    for (let i = 0; i < 110; i++) c.touch();
    for (const t of c.tokens) expect(t.length).toBeLessThanOrEqual(64 * 1024);
    const w = new World(c.ringId);
    const a = await w.login(c, desktop);
    for (const id of [0, Number.MAX_SAFE_INTEGER]) {
      const got: string[] = [];
      let since = 0;
      let pages = 0;
      for (;;) {
        await w.send(a, { t: "roster.get", id, since });
        const raw = a.sent[a.sent.length - 1]!;
        const f = JSON.parse(raw) as { id: number; rosters: string[]; more: boolean };
        expect(f.id).toBe(id);
        expect(Buffer.byteLength(raw)).toBeLessThanOrEqual(1024 * 1024);
        if (f.more) {
          // Maximal: with the next version, and its own `more`, the frame would not fit.
          const n = since + f.rosters.length;
          const next = [...f.rosters, c.tokens[n]!];
          expect(Buffer.byteLength(rosterChain(id, next, n + 1 < c.tokens.length))).toBeGreaterThan(1024 * 1024);
        }
        got.push(...f.rosters);
        since += f.rosters.length;
        pages++;
        if (!f.more) break;
      }
      expect(pages).toBeGreaterThanOrEqual(3);
      expect(got).toEqual(c.tokens);
    }
  });
});

const GW = "http://127.0.0.1:9";
const withGateway = (lease = 75_000): Config => ({ ...PAIR_DEFAULTS, origin: null, keys: null, authTimeoutMs: 3000, quota: null, pushGatewayUrl: GW, foregroundLeaseMs: lease });

function presenceOf(s: FakeSock, k: Keys): Record<string, unknown>[] {
  return s.frames().filter((f) => f.t === "presence" && f.signKey === k.signKey);
}

const settle = (w: World) => Promise.all(w.pending.splice(0));

describe("foreground (section 17)", () => {
  it("lists the caps, takes state from a Mobile only, broadcasts changes only, and carries it in welcome", async () => {
    const { desktop, daemon, mobile, c } = ring3();
    const w = new World(c.ringId, withGateway());
    const a = await w.login(c, desktop);
    expect(a.frames()[0]).toMatchObject({ caps: ["foreground", "push"] });
    expect(a.last()).toMatchObject({ t: "welcome", caps: ["foreground", "push"] });
    const m = await w.login(c, mobile, false);
    const d = await w.login(c, daemon, false);
    await w.send(d, { t: "state", foreground: true });
    expect(d.last()).toEqual({ t: "error", code: "bad_request", detail: "state" });
    expect(d.closedWith).toBeNull();
    await w.send(a, { t: "state", foreground: true });
    expect(a.last()).toMatchObject({ t: "error", code: "bad_request" });
    expect(w.core.anyForeground()).toBe(false);
    await w.send(m, { t: "state", foreground: true });
    expect(presenceOf(a, mobile).at(-1)).toEqual({ t: "presence", signKey: mobile.signKey, online: true, lastSeen: Math.floor(w.clock / 1000), lastReason: null, foreground: true, foregroundUntil: w.clock + 75_000 });
    expect(presenceOf(m, mobile)).toEqual([]);
    const n = presenceOf(a, mobile).length;
    await w.send(m, { t: "state", foreground: true });
    expect(presenceOf(a, mobile).length).toBe(n);
    expect(w.core.anyForeground()).toBe(true);
    // A device connecting now reads it in welcome.
    const d2 = await w.login(c, daemon, false);
    const wel = d2.last() as { presence: Record<string, unknown>[] };
    expect(wel.presence.find((p) => p.signKey === mobile.signKey)).toMatchObject({ foreground: true, foregroundUntil: w.clock + 75_000 });
    expect(wel.presence.find((p) => p.signKey === desktop.signKey)).not.toHaveProperty("foreground");
    await w.send(m, { t: "state", foreground: false });
    expect(presenceOf(a, mobile).at(-1)).toEqual({ t: "presence", signKey: mobile.signKey, online: true, lastSeen: Math.floor(w.clock / 1000), lastReason: null });
    expect(w.core.anyForeground()).toBe(false);
  });

  it("resets on bye, close, replacement, removal and a wake without the socket", async () => {
    const { desktop, mobile, c } = ring3();
    const w = new World(c.ringId, withGateway());
    const a = await w.login(c, desktop);
    let m = await w.login(c, mobile, false);
    const fg = async () => {
      await w.send(m, { t: "state", foreground: true });
      expect(presenceOf(a, mobile).at(-1)).toMatchObject({ foreground: true });
    };
    await fg();
    await w.send(m, { t: "bye", reason: "quit" });
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ online: false, lastReason: "quit" });
    expect(presenceOf(a, mobile).at(-1)).not.toHaveProperty("foreground");
    m = await w.login(c, mobile, false);
    expect(presenceOf(a, mobile).at(-1)).not.toHaveProperty("foreground");
    await fg();
    w.core.closed(m);
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ online: false, lastReason: "dropped" });
    m = await w.login(c, mobile, false);
    await fg();
    // Replaced: the new socket starts without it.
    m = await w.login(c, mobile, false);
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ online: true });
    expect(presenceOf(a, mobile).at(-1)).not.toHaveProperty("foreground");
    expect(w.core.anyForeground()).toBe(false);
    await fg();
    // A wake keeps a live socket's foreground (it is in the attachment), drops a vanished one's.
    w.fresh();
    w.core.init();
    expect(w.core.anyForeground()).toBe(true);
    m.readyState = 3;
    w.fresh();
    w.core.init();
    expect(w.core.anyForeground()).toBe(false);
    expect(w.presence(mobile)).toMatchObject({ online: false, lastReason: "dropped" });
    expect(w.presence(mobile)).not.toHaveProperty("foregroundUntil");
    // Removal.
    m = await w.login(c, mobile, false);
    await fg();
    const v3 = c.remove(mobile);
    await w.send(a, { t: "roster.put", id: 1, roster: v3 });
    expect(m.closedWith).toBe(CLOSE.REMOVED);
    expect(w.core.anyForeground()).toBe(false);
  });

  it("renews a lease at the alarm while the socket pings, and clears it once silent for a lease", async () => {
    const { desktop, mobile, c } = ring3();
    const w = new World(c.ringId, withGateway(3000));
    const a = await w.login(c, desktop);
    const m = await w.login(c, mobile, false);
    const t0 = w.clock;
    await w.send(m, { t: "state", foreground: true });
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ foregroundUntil: t0 + 3000 });
    // Renewal 1 s (a third of the lease) before it runs out.
    expect(w.alarms.at(-1)).toBe(t0 + 2000);
    w.clock = t0 + 1500;
    w.pings.set(m, w.clock);
    w.clock = t0 + 2000;
    w.core.alarm();
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ foreground: true, foregroundUntil: t0 + 4500 });
    expect(w.alarms.at(-1)).toBe(t0 + 3500);
    // A frame counts too.
    w.clock = t0 + 3000;
    await w.send(m, { t: "roster.get", id: 1, since: 2 });
    w.clock = t0 + 3500;
    w.core.alarm();
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ foregroundUntil: t0 + 6000 });
    // Silent: checked a few times, then cleared when the lease runs out, still online.
    const n = presenceOf(a, mobile).length;
    for (let i = 0; i < 20 && w.core.anyForeground(); i++) {
      w.clock = Math.max(w.clock, w.alarms.at(-1)!);
      w.core.alarm();
    }
    expect(w.clock).toBe(t0 + 6000);
    expect(presenceOf(a, mobile).length).toBe(n + 1);
    expect(presenceOf(a, mobile).at(-1)).toEqual({ t: "presence", signKey: mobile.signKey, online: true, lastSeen: Math.floor(t0 / 1000), lastReason: null });
    // A half-open socket keeps pushes off only until then.
    expect(w.core.anyForeground()).toBe(false);
  });

  it("counts a frame from its receipt, even while it waits behind a held verification", async () => {
    const { desktop, mobile, c } = ring3();
    const w = new World(c.ringId, withGateway(3000));
    const a = await w.login(c, desktop);
    const m = await w.login(c, mobile, false);
    const t0 = w.clock;
    let release!: () => void;
    const hold = () => {
      const held = new Promise<void>((r) => (release = r));
      w.verify = async (k, msg, sig) => {
        await held;
        return verifyStrict(k, msg, sig);
      };
    };
    // A state queued behind a held verification carries its own receipt time.
    hold();
    const put = w.send(m, { t: "roster.put", id: 1, roster: c.tokens[1] });
    w.clock = t0 + 100;
    const st = w.send(m, { t: "state", foreground: true });
    w.clock = t0 + 1000;
    release();
    await Promise.all([put, st]);
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ foreground: true, foregroundUntil: t0 + 3100 });
    // A frame queued behind a held verification renews the lease at the alarm by its receipt.
    hold();
    w.clock = t0 + 1500;
    const put2 = w.send(m, { t: "roster.put", id: 2, roster: c.tokens[1] });
    w.clock = t0 + 1600;
    const get = w.send(m, { t: "roster.get", id: 3, since: 2 });
    w.clock = t0 + 2100;
    w.core.alarm();
    expect(presenceOf(a, mobile).at(-1)).toMatchObject({ foreground: true, foregroundUntil: t0 + 4600 });
    w.clock = t0 + 3200; // past the first lease
    w.core.alarm();
    expect(w.core.anyForeground()).toBe(true);
    release();
    await Promise.all([put2, get]);
    expect(w.core.anyForeground()).toBe(true);
  });

  it("ends when a new head changes the member's role away from mobile, without a reconnect", async () => {
    const { desktop, mobile, c } = ring3();
    const w = new World(c.ringId, withGateway());
    const a = await w.login(c, desktop);
    const m = await w.login(c, mobile, false);
    await w.send(m, { t: "state", foreground: true });
    expect(w.core.anyForeground()).toBe(true);
    // One candidate that removes the phone and enrolls its key again as a Daemon.
    c.remove(mobile);
    c.enroll(mobile, "now a daemon", "daemon");
    const other = await w.login(c, c.daemon);
    expect(w.kv.get("head")).toBe(4);
    expect(m.closedWith).toBeNull();
    expect(w.core.anyForeground()).toBe(false);
    expect(presenceOf(a, mobile).at(-1)).toEqual({ t: "presence", signKey: mobile.signKey, online: true, lastSeen: Math.floor(w.clock / 1000), lastReason: null });
    // Now a Daemon: state is refused, and a new socket's welcome shows no foreground.
    await w.send(m, { t: "state", foreground: true });
    expect(m.last()).toEqual({ t: "error", code: "bad_request", detail: "state" });
    const wel = other.last() as { presence: Record<string, unknown>[] };
    expect(wel.presence.find((p) => p.signKey === mobile.signKey)).not.toHaveProperty("foreground");
  });

  it("counts the lease live at push time, before the alarm clears it", async () => {
    const { daemon, mobile, c } = ring3();
    const w = new World(c.ringId, withGateway(3000));
    const d = await w.login(c, daemon);
    const m = await w.login(c, mobile, false);
    await w.send(m, { t: "state", foreground: true });
    const push = (id: number) => ({ t: "push", id, blob: "opb1.k1.AAAA", sealedPayload: "AAAA", collapseId: "c" });
    w.clock += 2999;
    await w.send(d, push(1));
    expect(d.last()).toEqual({ t: "error", code: "push_failed", id: 1, detail: "foreground" });
    w.clock += 1;
    await w.send(d, push(2));
    await settle(w);
    expect(d.last()).toEqual({ t: "ok", id: 2 });
    expect(w.requests.length).toBe(1);
  });
});

describe("push (section 18)", () => {
  const push = (id: number, over: object = {}) => ({ t: "push", id, blob: "opb1.k1.AAAA", sealedPayload: "bm9pc2U", collapseId: "c-1", ...over });

  it("checks role, fields, foreground, gateway and in-flight in that order", async () => {
    const { desktop, daemon, mobile, c } = ring3();
    const none = new World(c.ringId);
    const nd = await none.login(c, daemon);
    await none.send(nd, push(1));
    expect(nd.last()).toEqual({ t: "error", code: "push_failed", id: 1, detail: "unavailable" });
    expect(nd.frames()[0]).toMatchObject({ caps: ["foreground"] });
    const w = new World(c.ringId, withGateway());
    const a = await w.login(c, desktop);
    const m = await w.login(c, mobile, false);
    const d = await w.login(c, daemon, false);
    // Role before fields.
    await w.send(a, push(2, { blob: "bad" }));
    expect(a.last()).toEqual({ t: "error", code: "push_failed", id: 2, detail: "role" });
    await w.send(m, push(3));
    expect(m.last()).toEqual({ t: "error", code: "push_failed", id: 3, detail: "role" });
    // Fields before foreground.
    await w.send(m, { t: "state", foreground: true });
    for (const [i, bad] of [{ blob: "opb2.nope.AAAA" }, { sealedPayload: "AA==" }, { sealedPayload: "" }, { collapseId: "" }, { collapseId: "c".repeat(65) }].entries()) {
      await w.send(d, push(10 + i, bad));
      expect(d.last()).toEqual({ t: "error", code: "bad_request", id: 10 + i });
    }
    await w.send(d, push(4));
    expect(d.last()).toEqual({ t: "error", code: "push_failed", id: 4, detail: "foreground" });
    await w.send(m, { t: "state", foreground: false });
    // Bad field types never decode: bad_request without an id.
    await w.send(d, { t: "push", id: 5, blob: 1, sealedPayload: "AAAA", collapseId: "c" });
    expect(d.last()).toEqual({ t: "error", code: "bad_request" });
    expect(w.requests).toEqual([]);
    // At most 8 in flight.
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    w.gateway = async () => {
      await held;
      return new Response("{}", { status: 200 });
    };
    for (let id = 20; id < 28; id++) await w.send(d, push(id));
    await w.send(d, push(28));
    expect(d.last()).toEqual({ t: "error", code: "push_failed", id: 28, detail: "busy" });
    release();
    await settle(w);
    expect(d.frames().filter((f) => f.t === "ok").map((f) => f.id)).toEqual([20, 21, 22, 23, 24, 25, 26, 27]);
    await w.send(d, push(29));
    await settle(w);
    expect(d.last()).toEqual({ t: "ok", id: 29 });
    expect(w.requests.length).toBe(9);
    expect(w.requests[0]).toEqual({ url: `${GW}/v1/push`, body: JSON.stringify({ blob: "opb1.k1.AAAA", sealedPayload: "bm9pc2U", collapseId: "c-1" }), redirect: "manual" });
  });

  it("maps the gateway's answers, and answers only a socket still open", async () => {
    const { daemon, c } = ring3();
    const w = new World(c.ringId, withGateway());
    const d = await w.login(c, daemon);
    const cases: [() => Promise<Response>, string | null][] = [
      [async () => new Response('{"delivered":true}', { status: 200 }), null],
      [async () => Response.json({ error: { code: "device_gone", message: "x" } }, { status: 410 }), "device_gone"],
      [async () => Response.json({ error: { code: "a".repeat(32) } }, { status: 400 }), "a".repeat(32)],
      ...["a".repeat(33), "Not-A-Code", "x1", "", 7].map((code): [() => Promise<Response>, string] => [async () => Response.json({ error: { code } }, { status: 400 }), "gateway"]),
      [async () => new Response("oops", { status: 500 }), "gateway"],
      [async () => new Response("{}", { status: 202 }), "gateway"],
      // A redirect is not followed, whatever its body says.
      [async () => Response.json({ error: { code: "moved" } }, { status: 302, headers: { location: "https://elsewhere.example" } }), "gateway"],
      [async () => new Response(null, { status: 307, headers: { location: "https://elsewhere.example" } }), "gateway"],
      [async () => Promise.reject(new TypeError("connection refused")), "unreachable"],
      [async () => Promise.reject(new DOMException("timed out", "TimeoutError")), "unreachable"],
    ];
    for (const [i, [answer, detail]] of cases.entries()) {
      w.gateway = answer;
      await w.send(d, push(i));
      await settle(w);
      expect(d.last()).toEqual(detail === null ? { t: "ok", id: i } : { t: "error", code: "push_failed", id: i, detail });
    }
    // The deadline: the request carries a 15 s timeout signal.
    let signal: AbortSignal | undefined;
    w.gateway = async (_b, s) => {
      signal = s;
      return new Response("{}", { status: 200 });
    };
    await w.send(d, push(50));
    await settle(w);
    expect(signal).toBeInstanceOf(AbortSignal);
    // Gone before the gateway answered: the answer is dropped.
    let release!: () => void;
    const held = new Promise<void>((r) => (release = r));
    w.gateway = async () => {
      await held;
      return new Response("{}", { status: 200 });
    };
    await w.send(d, push(60));
    const n = d.sent.length;
    d.close(1000);
    w.core.closed(d);
    release();
    await settle(w);
    expect(d.sent.length).toBe(n);
  });
});

it("proposal reader queue accounting stays in bounded preauth pool and cannot consume the member reserve", async () => {
  const c = new TestChain(new Keys(190), ORIGIN), world = new World(c.ringId);
  const member = await world.login(c, c.desktop);
  // Isolate admission/backlog accounting, not grant authentication (the latter is exercised
  // through signed public workerd sockets). Hold message execution before any authority use.
  let release!: () => void;
  const gate = new Promise<void>(ok => { release = ok; });
  const held = vi.spyOn(world.core, "message").mockImplementation(async () => { await gate; });
  const jobs: Promise<void>[] = [];
  try {
    for (let s = 0; s < 8; s++) {
      const reader = await world.open();
      reader.serializeAttachment({p:"proposal",grant:encode(new Uint8Array(32))});
      for (let n = 0; n < 64; n++) jobs.push(world.send(reader,{t:"proposal.get",cursor:0}));
    }
    expect(world.core.backlog.pre).toBe(512);
    const over = await world.open();
    over.serializeAttachment({p:"proposal",grant:encode(new Uint8Array(32))});
    await world.send(over,{t:"proposal.get",cursor:0});
    expect(over.closedWith).toBe(CLOSE.BAD_REQUEST);
    expect(over.last().code).toBe("too_large");
    jobs.push(world.send(member,{t:"roster.get",id:1,since:0}));
    expect(world.core.backlog.events).toBe(513);
    expect(world.core.backlog.pre).toBe(512);
    expect(member.closedWith).toBeNull();
  } finally {
    release();await Promise.all(jobs);held.mockRestore();
  }
});

describe("joining a Ring", () => {
  /** `k` connects and brings the whole chain; what the Relay answers. */
  async function connect(w: World, c: TestChain, k: Keys): Promise<Record<string, unknown>> {
    const s = await w.open();
    await w.send(s, { t: "auth.chain", rosters: c.tokens });
    await w.send(s, auth(k, w.ring, (s.frames()[0] as { nonce: string }).nonce));
    return s.last();
  }

  it("a consent that has run out on the Relay's clock never enrolls the device that brings it at connect", async () => {
    for (const late of [0, 1]) {
      const [desktop, phone] = [new Keys(1), new Keys(4)];
      const c = new TestChain(desktop, ORIGIN);
      const w = new World(c.ringId);
      const d = await w.login(c, desktop);
      c.enroll(phone, "phone", "mobile"); // its consent holds for 600 s
      const runsOut = c.head.issuedAt + 600;
      c.touch(); // a newer version, whose consent runs out a second later, does not cover for it
      w.clock = (runsOut + late) * 1000;
      const answer = await connect(w, c, phone);
      await w.send(d, { t: "env", to: phone.signKey, payload: "aGk" });
      if (late === 0) {
        expect(answer).toMatchObject({ t: "welcome", rosterVersion: 3 });
        expect(d.closedWith).toBeNull();
      } else {
        expect(answer).toEqual({ t: "error", code: "roster_invalid", detail: "invalid" });
        expect(d.last()).toEqual({ t: "error", code: "unknown_recipient", to: phone.signKey });
      }
    }
  });

  /** Devices that are invited to `c`'s Ring and read what they shall consent to. */
  function invitations(w: World, c: TestChain) {
    /** `guest` asks to read what `handle` grants. */
    const read = async (guest: Keys, handle: ProposalHandle) => {
      const reader = await w.open();
      const nonce = (reader.frames()[0] as { nonce: string }).nonce;
      await w.send(reader, { t: "proposal.read", handle, sig: encode(guest.sign(readMessage(handle, ORIGIN, nonce))) });
      return reader;
    };
    /** `by` creates a proposal for a new device, which opens it. */
    const invite = async (by: Keys, n: number) => {
      const creator = await w.login(c, by);
      const guest = new Keys(20 + n);
      const r = c.draft({ type: "enroll", enrollmentId: eid(200 + n), proofs: [] }, by);
      r.members.push(memberOf(guest, `guest ${n}`, "daemon", r.issuedAt));
      r.membership.enrollments.push({ id: eid(200 + n), kind: "daemon", members: [guest.signKey], enrolledAt: r.issuedAt });
      const proposal = JSON.stringify(r);
      await w.send(creator, { t: "proposal.create", id: n, operation: eid(210 + n), head: tokenHash(c.tokens.at(-1)!), guest: guest.signKey, context: eid(9), expiresAt: r.issuedAt + 600, proposal });
      expect(creator.last().t, JSON.stringify(creator.last())).toBe("proposal.created");
      const handle = creator.last().handle as ProposalHandle;
      const reader = await read(guest, handle);
      expect(reader.last().t, `guest ${n}: ${JSON.stringify(reader.last())}`).toBe("proposal.ready");
      return { creator, guest, reader, handle, proposal };
    };
    return { read, invite };
  }

  it("two devices that join at once each read their own proposal, and only that, whatever happens to the other's", async () => {
    const { desktop, mobile, c, w } = ring3();
    const { read, invite } = invitations(w, c);
    const one = await invite(desktop, 1);
    const two = await invite(mobile, 2);
    // The other's grant, under its own name or the other's.
    for (const handle of [two.handle, { ...two.handle, guest: one.guest.signKey }]) expect((await read(one.guest, handle)).last()).toEqual({ t: "error", code: "bad_signature" });
    await w.send(one.creator, { t: "proposal.cancel", id: 3, grant: one.handle.grant });
    expect(one.creator.last()).toEqual({ t: "ok", id: 3 });
    expect(one.reader.closedWith).toBe(CLOSE.REFUSED);
    await w.send(two.reader, { t: "proposal.get", cursor: 0 });
    expect(two.reader.last()).toEqual({ t: "proposal.page", cursor: 0, chain: c.tokens, proposal: two.proposal });
  });

  it("an invitation ends with the connection that made it: after its approver reconnects nobody reads it, and a new one can be made", async () => {
    const { mobile, c, w } = ring3();
    const { read, invite } = invitations(w, c);
    const old = await invite(mobile, 1);
    // The phone comes back on a new connection before its old one is known to be gone.
    const again = await invite(mobile, 2);
    expect(old.creator.closedWith).toBe(CLOSE.REPLACED);
    expect(old.reader.closedWith).toBe(CLOSE.REFUSED);
    expect((await read(old.guest, old.handle)).last()).toEqual({ t: "error", code: "bad_signature" });
    await w.send(again.reader, { t: "proposal.get", cursor: 0 });
    expect(again.reader.last()).toMatchObject({ t: "proposal.page", proposal: again.proposal });
  });

  it("a removed device is cut off at once, also when the version that removes it arrives together with one that adds another", async () => {
    const { desktop, daemon, mobile, c, w } = ring3();
    const d = await w.login(c, desktop);
    const removed = await w.login(c, mobile, false);
    c.remove(mobile);
    c.enroll(new Keys(9), "new phone", "mobile");
    await w.login(c, daemon); // was away, and brings both versions
    expect(removed.closedWith).toBe(CLOSE.REMOVED);
    expect(removed.last()).toEqual({ t: "error", code: "removed" });
    await w.send(d, { t: "env", to: mobile.signKey, payload: "aGk" });
    expect(d.last()).toEqual({ t: "error", code: "unknown_recipient", to: mobile.signKey });
  });
});
