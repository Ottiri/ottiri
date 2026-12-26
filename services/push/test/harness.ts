// Starts the provider fakes and one gateway target, chosen by TARGET (memory | workers | deno):
//   memory:  createGateway + MemoryStore behind node:http, in this process (the fast inner loop);
//   workers: the Worker with its Durable Object under local workerd (wrangler unstable_dev);
//   deno:    real Deno (npm "deno") running adapters/deno/test-main.ts with in-memory Deno KV.
// The same black-box HTTP suite runs against all three. The clock is the x-test-now header.

import { spawn, type ChildProcess } from "node:child_process";
import http from "node:http";
import { Readable } from "node:stream";
import type { AddressInfo } from "node:net";
import { fileURLToPath } from "node:url";
import path from "node:path";
import { loadConfig, type Env } from "../core/config.ts";
import { createGateway } from "../core/gateway.ts";
import { MemoryStore } from "../core/store-memory.ts";
import type { GatewayStore } from "../core/store.ts";
import { aesKeyB64, ed25519Jwk, es256P8, randomId, rsaServiceAccount } from "./fakes/keys.ts";
import { type AppStoreSub, Fakes } from "./fakes/server.ts";
import { type FakeChain, makeChain, makeRoot, rootB64, signJws, transactionPayload } from "./fakes/storekit.ts";
import type { PlaySubscription } from "../core/play.ts";
import { accessBody, registerBody, type Signer, TestRing } from "./ring.ts";

export type Target = "memory" | "workers" | "deno";

export const BUNDLE_ID = "com.ottiri.app";
export const PUSH_PRODUCT = "ottiri.push.monthly";
export const HOSTED_PRODUCT = "ottiri.hosted.monthly";
export const DAY = 24 * 3600 * 1000;
/** A fixed base time; tests move the clock with the x-test-now header. */
export const T0 = Date.UTC(2026, 9, 5, 10, 0, 0);

/** The rate limit of the memory target, as in wrangler.test.jsonc: per key and minute of the real clock. */
export const RATE_LIMIT = 60;
function limiter(): (key: string) => Promise<boolean> {
  const seen = new Map<string, number>();
  return async (key) => {
    const k = `${Math.floor(Date.now() / 60_000)}|${key}`;
    seen.set(k, (seen.get(k) ?? 0) + 1);
    return seen.get(k)! <= RATE_LIMIT;
  };
}
/** Every request of the suite comes from another client, unless a test says which one. */
const someClient = () => Array.from(crypto.getRandomValues(new Uint8Array(4)), (b, i) => (i === 0 ? 1 + (b % 200) : b)).join(".");

const PUSH_DIR = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export type Reply = { status: number; json: any };

export type Harness = {
  target: Target;
  url: string;
  fakes: Fakes;
  chain: FakeChain;
  env: Env;
  call(method: string, p: string, body: unknown, now: number, headers?: Record<string, string>): Promise<Reply>;
  /**
   * Holds the next request sent with `hold: id` at its boundary (a registration before it issues, a
   * push before its final check) until `release()`. `reached` resolves once the gateway is there.
   */
  holdAt(id: string): { reached: Promise<void>; release: () => void };
  /**
   * POST /v2/register: `req` is the signed request's fields (`ringId` is the Ring; `at` defaults to
   * `now`), signed by `by` (default: the Ring's first phone), with the Ring's chain (or `rosters`).
   */
  register(req: RegisterInput, now: number, o?: { by?: Signer; at?: number; rosters?: string[]; hold?: string }): Promise<Reply>;
  /** POST /v2/access: `op`, signed by `by` (default: the Ring's first Desktop), with the Ring's chain (or `rosters`). */
  access(ring: TestRing, op: unknown, now: number, o?: { by?: Signer; at?: number; rosters?: string[]; hold?: string }): Promise<Reply>;
  /** Memory target only: the store, for write counts and state checks. */
  store: MemoryStore | null;
  push(body: Record<string, unknown>, now: number, o?: { hold?: string }): Promise<Reply>;
  /** Scripts an App Store subscription in the fake Server API and returns a signed transaction for it. */
  apple(sub: Partial<AppStoreSub> & { expiresDate: number }, now: number, otid?: string): Promise<{ otid: string; signedTransaction: string }>;
  /** Scripts a Play subscription for a fresh purchase token. */
  playSub(sub: Partial<PlaySubscription> & { expiresAt?: number; productId?: string }, token?: string): string;
  /**
   * Memory target only: one run of the acknowledgement scheduler at `now` (the adapters run theirs on
   * timers). `tick` is the clock each attempt reads (default: `now`, fixed).
   */
  tickAcks(now: number, tick?: () => number): Promise<number>;
  stop(): Promise<void>;
};

export function targetFromEnv(): Target {
  const t = process.env.TARGET ?? "memory";
  if (t !== "memory" && t !== "workers" && t !== "deno") throw new Error(`unknown TARGET ${t}`);
  return t;
}

export type RegisterInput = { ringId: TestRing; platform: unknown; deviceToken?: unknown; apnsEnv?: unknown; proof: unknown } & Record<string, unknown>;

/** A new Ring with a real Roster chain and one phone. */
export const newRing = () => new TestRing();
export const newToken = () => randomId("dt");

export async function startHarness(
  opts: {
    target?: Target;
    env?: Env;
    /** memory target only: wrap the store (test hooks) */
    wrapStore?: (s: GatewayStore) => GatewayStore;
    /** memory target only: listen on this port (default: any free one) */
    port?: number;
    /**
     * workers and deno: a directory for the gateway's storage, so a second harness started on it after
     * this one stopped sees the same records (a new deployment of the same gateway).
     */
    persistTo?: string;
  } = {},
): Promise<Harness> {
  const target = opts.target ?? targetFromEnv();
  const root = await makeRoot();
  const chain = await makeChain(root);
  const fakes = new Fakes(chain, BUNDLE_ID);
  await fakes.start();
  const sa = await rsaServiceAccount(`${fakes.url}/oauth/token`);
  const env: Env = {
    ENTITLEMENT_SIGNING_JWK: JSON.stringify(await ed25519Jwk()),
    PUSH_BLOB_KEYS: JSON.stringify({ k1: aesKeyB64() }),
    PUSH_BLOB_ACTIVE_KID: "k1",
    PRODUCT_TIERS: JSON.stringify({ [PUSH_PRODUCT]: "push", [HOSTED_PRODUCT]: "hosted" }),
    QUOTA_PER_REF_DAY: "5",
    ATTEMPTS_PER_REF_DAY: "40",
    APPSTORE_BUNDLE_ID: BUNDLE_ID,
    APPLE_ROOT_CERTS_B64: rootB64(root.cert),
    APPSTORE_ENVIRONMENTS: "Production,Sandbox",
    APPSTORE_ISSUER_ID: "57246542-96fe-1a63-e053-0824d011072a",
    APPSTORE_KEY_ID: "ASKEY12345",
    APPSTORE_PRIVATE_KEY: (await es256P8()).pem,
    APPSTORE_API_BASE_PROD: `${fakes.url}/appstore`,
    APPSTORE_API_BASE_SANDBOX: `${fakes.url}/appstore-sandbox`,
    APNS_TEAM_ID: "TEAM123456",
    APNS_KEY_ID: "APNSKEY123",
    APNS_PRIVATE_KEY: (await es256P8()).pem,
    APNS_BASE_PROD: `${fakes.url}/apns`,
    APNS_BASE_DEV: `${fakes.url}/apns-dev`,
    PLAY_PACKAGE_NAME: BUNDLE_ID,
    GOOGLE_SERVICE_ACCOUNT_JSON: sa.json,
    PLAY_API_BASE: `${fakes.url}/play`,
    FCM_PROJECT_ID: "ottiri-test",
    FCM_API_BASE: `${fakes.url}/fcm`,
    // Owed acknowledgements are retried by traffic and tickAcks only, unless a test turns the
    // adapters' schedulers on (their timers run on the real clock, the tests mostly on T0). Only the
    // test entries read this switch.
    TEST_ACK_SCHEDULER: "off",
    // Only the test entries read this: where a request with x-test-hold waits (the fakes server).
    TEST_HOLD_URL: fakes.url,
    ...opts.env,
  };

  let url: string;
  let stopTarget: () => Promise<void>;
  let tickAcks: (now: number, tick?: () => number) => Promise<number> = async () => {
    throw new Error(`tickAcks: the ${target} target runs its own scheduler`);
  };
  let memory: MemoryStore | null = null;
  if (target === "memory") {
    memory = new MemoryStore();
    const gw = createGateway({
      config: await loadConfig(env),
      store: opts.wrapStore ? opts.wrapStore(memory) : memory,
      limit: limiter(),
      // x-test-now: a fixed clock; x-test-offset: the real clock shifted (it advances during a slow request).
      now: (req) => Number(req.headers.get("x-test-now")) || Date.now() + Number(req.headers.get("x-test-offset") ?? 0),
      hold: async (req, point) => {
        const [at, id] = (req.headers.get("x-test-hold") ?? "").split(":");
        if (at === point) await fetch(`${fakes.url}/hold/${id}`).then((r) => r.body?.cancel());
      },
    });
    tickAcks = (now, tick) => gw.runDueAcks(now, tick ?? (() => now));
    const server = http.createServer(async (req, res) => {
      const headers = new Headers();
      for (const [k, v] of Object.entries(req.headers)) if (typeof v === "string") headers.set(k, v);
      const r = new Request(`http://127.0.0.1${req.url}`, {
        method: req.method ?? "GET",
        headers,
        // Streamed, so the gateway's body limit is exercised without buffering here.
        ...(req.method !== "GET" && req.method !== "HEAD" ? { body: Readable.toWeb(req) as ReadableStream, duplex: "half" } : {}),
      } as RequestInit);
      const out = await gw.fetch(r);
      out.headers.set("x-test-adapter", "memory");
      res.writeHead(out.status, Object.fromEntries(out.headers));
      res.end(Buffer.from(await out.arrayBuffer()));
    });
    await new Promise<void>((resolve, reject) => {
      server.once("error", reject);
      server.listen(opts.port ?? 0, "127.0.0.1", resolve);
    });
    url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    stopTarget = async () => {
      server.closeAllConnections();
      await new Promise<void>((r) => server.close(() => r()));
    };
  } else if (target === "workers") {
    const { unstable_dev } = await import("wrangler");
    const vars: Record<string, string> = {};
    for (const [k, v] of Object.entries(env)) if (v !== undefined) vars[k] = v;
    const worker = await unstable_dev(path.join(PUSH_DIR, "adapters/workers/test-entry.ts"), {
      config: path.join(PUSH_DIR, "adapters/workers/wrangler.test.jsonc"),
      vars,
      ip: "127.0.0.1",
      ...(opts.persistTo ? { persist: true, persistTo: opts.persistTo } : { persist: false }),
      logLevel: "warn",
      experimental: { disableExperimentalWarning: true, disableDevRegistry: true },
    });
    url = `http://127.0.0.1:${worker.port}`;
    stopTarget = () => worker.stop();
  } else {
    const child = spawn(
      path.join(PUSH_DIR, "node_modules/.bin/deno"),
      ["run", "--unstable-kv", "--allow-net", "--allow-env", "--allow-read", "--allow-write", "adapters/deno/test-main.ts"],
      { cwd: PUSH_DIR, env: { ...process.env, ...env, ...(opts.persistTo ? { TEST_KV_PATH: path.join(opts.persistTo, "kv.sqlite") } : {}), DENO_NO_UPDATE_CHECK: "1", NO_COLOR: "1" }, stdio: ["ignore", "pipe", "inherit"] },
    );
    url = await new Promise<string>((resolve, reject) => {
      let out = "";
      child.stdout!.on("data", (d: Buffer) => {
        out += d.toString();
        const m = out.match(/LISTENING (\d+)/);
        if (m) resolve(`http://127.0.0.1:${m[1]}`);
      });
      child.on("exit", (code) => reject(new Error(`deno exited with ${code}: ${out}`)));
    });
    stopTarget = () => killChild(child);
  }

  const probe = await fetch(`${url}/healthz`);
  if (probe.headers.get("x-test-adapter") !== target) throw new Error(`harness reached ${probe.headers.get("x-test-adapter")}, not ${target}`);

  const call = async (method: string, p: string, body: unknown, now: number, headers: Record<string, string> = {}): Promise<Reply> => {
    const res = await fetch(url + p, {
      method,
      headers: { "content-type": "application/json", "x-test-now": String(now), "cf-connecting-ip": someClient(), ...headers },
      ...(body !== undefined ? { body: typeof body === "string" ? body : JSON.stringify(body) } : {}),
    });
    const text = await res.text();
    let json: unknown = text;
    try {
      json = JSON.parse(text);
    } catch {
      /* plain text */
    }
    return { status: res.status, json };
  };

  return {
    target,
    url,
    fakes,
    chain,
    env,
    call,
    tickAcks: (now, tick) => tickAcks(now, tick),
    store: memory,
    holdAt: (id) => fakes.hold((r) => r.path === `/hold/${id}`),
    register: (req, now, o = {}) =>
      call(
        "POST",
        "/v2/register",
        registerBody({ at: o.at ?? Math.floor(now / 1000), ...req }, o.by ?? req.ringId.phone, o.rosters ?? req.ringId.tokens),
        now,
        o.hold ? { "x-test-hold": `issue:${o.hold}` } : {},
      ),
    access: (ring, op, now, o = {}) =>
      call(
        "POST",
        "/v2/access",
        accessBody({ ringId: ring, at: o.at ?? Math.floor(now / 1000), op }, o.by ?? ring.desktop, o.rosters ?? ring.tokens),
        now,
        o.hold ? { "x-test-hold": `issue:${o.hold}` } : {},
      ),
    push: (body, now, o = {}) => call("POST", "/v1/push", body, now, o.hold ? { "x-test-hold": `send:${o.hold}` } : {}),
    async apple(sub, now, otid = String(2_000_000_000_000 + Math.floor(Math.random() * 1e12))) {
      fakes.appstore.set(otid, { status: 1, productId: PUSH_PRODUCT, ...sub });
      const signedTransaction = await signJws(
        chain,
        transactionPayload({
          originalTransactionId: otid,
          productId: sub.productId ?? PUSH_PRODUCT,
          bundleId: BUNDLE_ID,
          expiresDate: sub.expiresDate,
          signedDate: now,
          environment: sub.environment ?? "Production",
        }),
      );
      return { otid, signedTransaction };
    },
    playSub(sub, token = randomId("play")) {
      const { expiresAt, productId, ...rest } = sub;
      fakes.play.set(token, {
        subscriptionState: "SUBSCRIPTION_STATE_ACTIVE",
        lineItems: [{ productId: productId ?? PUSH_PRODUCT, expiryTime: new Date(expiresAt ?? T0 + 30 * DAY).toISOString() }],
        ...rest,
      });
      return token;
    },
    async stop() {
      await stopTarget();
      await fakes.stop();
    },
  };
}

async function killChild(child: ChildProcess): Promise<void> {
  if (child.exitCode !== null) return;
  await new Promise<void>((r) => {
    child.once("exit", () => r());
    child.kill("SIGTERM");
  });
}
