// The whole way of an access code, with nothing faked (npm run test:relay): the push Worker as
// `npm run dev:access` starts it, and the Relay's production bundle in local workerd, Hosted by that
// gateway's key. A Ring without access is limited on the Relay; its Desktop enters a code, puts the
// pass on the Relay, and the Ring's sessions are not limited any more.
import { type ChildProcess, spawn } from "node:child_process";
import { mkdirSync, mkdtempSync, readdirSync, rmSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, beforeAll, describe, expect, it } from "vitest";
import { encode } from "../../../relay/src/b64.ts";
import { codeHash, displayCode, randomCode } from "../../core/access.ts";
import { accessBody, type Signer, TestRing } from "../ring.ts";

const PUSH_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "../..");
const RELAY_DIR = path.resolve(PUSH_DIR, "../relay");
const OWNER_CODE = randomCode();

const children: ChildProcess[] = [];
const sockets: WebSocket[] = [];
let dir: string;
let gateway: string;
let relay: string;

const freePort = () =>
  new Promise<number>((ok) => {
    const s = net.createServer();
    s.listen(0, "127.0.0.1", () => {
      const { port } = s.address() as net.AddressInfo;
      s.close(() => ok(port));
    });
  });

beforeAll(async () => {
  dir = mkdtempSync(path.join(tmpdir(), "ottiri-access-e2e-"));
  const child = spawn(process.execPath, ["--experimental-strip-types", "--no-warnings=ExperimentalWarning", "scripts/dev-access.ts", "--port", String(await freePort()), "--owner-code-hash", codeHash(OWNER_CODE)], {
    cwd: PUSH_DIR,
    stdio: ["ignore", "pipe", "inherit"],
  });
  children.push(child);
  const printed = await new Promise<Record<string, string>>((ok, fail) => {
    let out = "";
    child.once("exit", (c) => fail(new Error(`dev-access exited with ${c}: ${out}`)));
    child.stdout!.on("data", (d: Buffer) => {
      out += d.toString();
      if (/^ready$/m.test(out)) ok(Object.fromEntries([...out.matchAll(/^([A-Z_]+)=(.*)$/gm)].map((m) => [m[1]!, m[2]!])));
    });
  });
  // An owner code hash was given, so no code is made and printed.
  expect(Object.keys(printed)).toEqual(["GATEWAY_URL", "GATEWAY_PUBLIC_KEYS"]);
  gateway = printed.GATEWAY_URL!;

  const port = await freePort();
  relay = `ws://127.0.0.1:${port}`;
  mkdirSync(path.join(dir, "data"));
  const base = path.join(RELAY_DIR, "node_modules/@cloudflare");
  const bin = readdirSync(base).find((p) => p.startsWith("workerd-"))!;
  const env = Object.fromEntries(Object.entries(process.env).filter(([k]) => ["PATH", "HOME", "TMPDIR"].includes(k)));
  children.push(
    spawn(path.join(base, bin, "bin/workerd"), ["serve", "workerd/config.capnp", `--socket-addr=http=127.0.0.1:${port}`, `--directory-path=disk=${dir}/data`], {
      cwd: RELAY_DIR,
      stdio: ["ignore", "ignore", "inherit"],
      env: { ...env, HOSTED: "1", GATEWAY_PUBLIC_KEYS: printed.GATEWAY_PUBLIC_KEYS! },
    }),
  );
  for (let i = 0; ; i++) {
    if (await fetch(`${relay.replace("ws:", "http:")}/healthz`).then((r) => r.ok, () => false)) break;
    if (i > 200) throw new Error("the Relay did not start; `npm run test:relay` builds its bundle");
    await new Promise((r) => setTimeout(r, 50));
  }
});
afterAll(async () => {
  for (const s of sockets) s.close();
  for (const c of children) {
    if (c.exitCode !== null) continue;
    const gone = new Promise((r) => c.once("exit", r));
    c.kill("SIGTERM");
    await gone;
  }
  if (dir) rmSync(dir, { recursive: true, force: true });
});

type Frame = Record<string, any>;

/** One device's session on the Relay. */
class Device {
  private readonly ws: WebSocket;
  private readonly queue: Frame[] = [];
  private wake = () => {};
  private readonly challenge: Promise<Frame>;
  constructor(private readonly ringId: string) {
    this.ws = new WebSocket(`${relay}/v1/ring/${ringId}`);
    sockets.push(this.ws);
    this.ws.addEventListener("message", (e) => {
      this.queue.push(JSON.parse(String(e.data)));
      this.wake();
    });
    this.challenge = this.until((f) => f.t === "challenge");
  }
  send(f: Frame) {
    this.ws.send(JSON.stringify(f));
  }
  /** The next frame that `want` accepts; others are dropped. */
  async until(want: (f: Frame) => boolean): Promise<Frame> {
    const end = Date.now() + 10_000;
    for (;;) {
      const f = this.queue.shift();
      if (f && want(f)) return f;
      if (f) continue;
      if (Date.now() > end) throw new Error("no such frame");
      await new Promise<void>((r) => {
        this.wake = r;
        setTimeout(r, 50);
      });
    }
  }
  async request(f: Frame): Promise<Frame> {
    await this.challenge;
    this.send(f);
    return this.until((r) => r.id === f.id);
  }
  async login(by: Signer, tokens: string[]): Promise<Frame> {
    const { nonce } = await this.challenge;
    this.send({ t: "auth.chain", rosters: tokens });
    this.send({ t: "auth", signKey: by.signKey, sig: encode(by.sign(`ottiri-relay-auth-v1\n${relay}\n${this.ringId}\n${nonce}\n${by.signKey}`)) });
    return this.until((r) => r.t === "welcome" || r.t === "error");
  }
}

async function access(ring: TestRing, op: unknown): Promise<{ status: number; json: any }> {
  const r = await fetch(`${gateway}/v2/access`, { method: "POST", body: JSON.stringify(accessBody({ ringId: ring, at: Math.floor(Date.now() / 1000), op }, ring.desktop, ring.tokens)) });
  return { status: r.status, json: await r.json() };
}

/** A new Ring for the real Relay: it exists there once a device of it has connected. */
function relayRing(): TestRing {
  return new TestRing({ phones: 0, relay: { url: relay, at: Math.floor(Date.now() / 1000) } });
}

describe("an access code opens the Hosted Relay", () => {
  it("limited before, not limited after, for the sessions that are open and for new ones", async () => {
    const [owner, ring] = [relayRing(), relayRing()];
    const desktop = new Device(ring.id);
    expect(await desktop.login(ring.desktop, ring.tokens)).toMatchObject({ t: "welcome", limited: true });
    const daemon = new Device(ring.id);
    expect(await daemon.login(ring.daemon, ring.tokens)).toMatchObject({ t: "welcome", limited: true });
    const payload = encode(new TextEncoder().encode("hello"));
    desktop.send({ t: "env", to: ring.daemon.signKey, payload });
    expect(await desktop.until((f) => f.t === "error")).toMatchObject({ code: "entitlement_required" });

    // The owner makes a code and passes it on; the friend's Desktop enters it.
    expect((await access(ring, { type: "pass" })).json.error.code).toBe("no_access");
    expect((await access(owner, { type: "redeem", code: displayCode(OWNER_CODE) })).json.access).toEqual({ owner: true, endsAt: null });
    const code = displayCode(randomCode());
    expect((await access(owner, { type: "create", id: encode(new Uint8Array(16).fill(1)), label: "Jonas", length: 30 * 86400, code })).status).toBe(200);
    const redeemed = await access(ring, { type: "redeem", code });
    expect(redeemed.json.access.owner).toBe(false);

    // Another Ring's pass does not help.
    const foreign = await access(owner, { type: "pass" });
    expect(await desktop.request({ t: "entitlement.put", id: 5, token: foreign.json.pass.token })).toMatchObject({ t: "error", code: "entitlement_invalid", detail: "ring_mismatch" });
    expect(await desktop.request({ t: "entitlement.put", id: 6, token: redeemed.json.pass.token })).toMatchObject({ t: "ok" });
    // The Daemon's open session is told, and envelopes pass.
    // The Relay names `limited` only when a session is.
    const told = await daemon.until((f) => f.t === "entitlement");
    expect([told.token, told.limited]).toEqual([redeemed.json.pass.token, undefined]);
    desktop.send({ t: "env", to: ring.daemon.signKey, payload });
    expect(await daemon.until((f) => f.t === "env")).toMatchObject({ from: ring.desktop.signKey, payload });
    const fresh = await new Device(ring.id).login(ring.desktop, ring.tokens);
    expect([fresh.t, fresh.entitlement, fresh.limited]).toEqual(["welcome", redeemed.json.pass.token, undefined]);
  });
});
