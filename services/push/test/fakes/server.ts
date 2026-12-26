// In-process fakes for every provider the Push Gateway calls, on one node:http server:
//   POST /apns/3/device/:token, /apns-dev/3/device/:token   (APNs production / development)
//   POST /fcm/v1/projects/:p/messages:send                  (FCM v1)
//   GET  /play/androidpublisher/v3/applications/:pkg/purchases/subscriptionsv2/tokens/:t
//   POST /play/androidpublisher/v3/applications/:pkg/purchases/subscriptions/:sub/tokens/:t:acknowledge
//   POST /oauth/token                                       (Google OAuth, JWT bearer)
//   GET  /appstore/inApps/v1/subscriptions/:otid, /appstore-sandbox/...   (App Store Server API)
// Every request is recorded; responses are scripted per token; `hold` pauses matching requests
// until released, which the race tests use as a barrier.

import http from "node:http";
import type { AddressInfo } from "node:net";
import { type FakeChain, signJws, transactionPayload } from "./storekit.ts";
import type { PlaySubscription } from "../../core/play.ts";

export type Recorded = { method: string; path: string; headers: Record<string, string>; body: string; json?: unknown };

export type ScriptedResponse = { status: number; body?: unknown; destroy?: boolean };

export type AppStoreSub = {
  /** 1 active, 2 expired, 3 billing retry, 4 billing grace, 5 revoked. */
  status: number;
  productId: string;
  expiresDate: number;
  gracePeriodExpiresDate?: number;
  revocationDate?: number;
  environment?: "Production" | "Sandbox";
  /** Renewal info autoRenewStatus: 1 on (default), 0 off (cancelled, still active until expiresDate). */
  autoRenewStatus?: 0 | 1;
};

/** A dev Play token "fake-<push|hosted>-<minutes>-<rand>": the tier, and the lifetime in minutes. */
export const FAKE_PLAY_TOKEN_RE = /^fake-(push|hosted)-([1-9][0-9]{0,6})-[A-Za-z0-9_-]{1,64}$/;

type Hold = { match: (r: Recorded) => boolean; reached: () => void; release: Promise<void> };

export class Fakes {
  readonly requests: Recorded[] = [];
  readonly apns = new Map<string, ScriptedResponse>();
  readonly fcm = new Map<string, ScriptedResponse>();
  readonly play = new Map<string, PlaySubscription | ScriptedResponse>();
  readonly appstore = new Map<string, AppStoreSub | ScriptedResponse>();
  /** Scripted answers to a Play acknowledge, by purchase token (default 200, which also acknowledges). */
  readonly playAck = new Map<string, ScriptedResponse>();
  /**
   * Answers a Play token the `play` map does not know (the dev fake gateway's hook): a subscription to
   * record under that token, or null for 404. Called once per token; the result is kept.
   */
  playFallback: ((token: string) => PlaySubscription | null) | null = null;
  oauthResponse: ScriptedResponse | null = null;
  private holds: Hold[] = [];
  private server!: http.Server;
  url = "";

  constructor(
    private readonly chain: FakeChain,
    private readonly bundleId: string,
  ) {}

  async start(): Promise<void> {
    this.server = http.createServer((req, res) => void this.handle(req, res));
    await new Promise<void>((r) => this.server.listen(0, "127.0.0.1", r));
    this.url = `http://127.0.0.1:${(this.server.address() as AddressInfo).port}`;
  }

  async stop(): Promise<void> {
    this.server.closeAllConnections();
    await new Promise<void>((r) => this.server.close(() => r()));
  }

  /** Pauses the first request matching `match` until `release()`; `reached` resolves once it arrives. */
  hold(match: (r: Recorded) => boolean): { reached: Promise<void>; release: () => void } {
    let release!: () => void;
    let reached!: () => void;
    const reachedP = new Promise<void>((r) => (reached = r));
    const releaseP = new Promise<void>((r) => (release = r));
    this.holds.push({ match, reached, release: releaseP });
    return { reached: reachedP, release };
  }

  of(prefix: string): Recorded[] {
    return this.requests.filter((r) => r.path.startsWith(prefix));
  }

  private async handle(req: http.IncomingMessage, res: http.ServerResponse): Promise<void> {
    const chunks: Buffer[] = [];
    for await (const c of req) chunks.push(c as Buffer);
    const body = Buffer.concat(chunks).toString("utf8");
    const rec: Recorded = {
      method: req.method ?? "",
      path: decodeURI(req.url ?? ""),
      headers: Object.fromEntries(Object.entries(req.headers).map(([k, v]) => [k, Array.isArray(v) ? v.join(",") : (v ?? "")])),
      body,
    };
    try {
      rec.json = body ? JSON.parse(body) : undefined;
    } catch {
      /* not JSON */
    }
    this.requests.push(rec);
    const hold = this.holds.find((h) => h.match(rec));
    if (hold) {
      this.holds = this.holds.filter((h) => h !== hold);
      hold.reached();
      await hold.release;
    }
    const out = await this.route(rec);
    if (out.destroy) {
      req.socket.destroy();
      return;
    }
    res.writeHead(out.status, { "content-type": "application/json" });
    res.end(out.body === undefined ? "" : JSON.stringify(out.body));
  }

  private async route(r: Recorded): Promise<ScriptedResponse> {
    let m: RegExpMatchArray | null;
    if (r.method === "POST" && (m = r.path.match(/^\/apns(?:-dev)?\/3\/device\/(.+)$/))) {
      return this.apns.get(m[1]!) ?? { status: 200 };
    }
    if (r.method === "POST" && /^\/fcm\/v1\/projects\/[^/]+\/messages:send$/.test(r.path)) {
      const token = (r.json as { message?: { token?: string } })?.message?.token ?? "";
      return this.fcm.get(token) ?? { status: 200, body: { name: `projects/p/messages/${this.requests.length}` } };
    }
    if (r.method === "POST" && r.path === "/oauth/token") {
      return this.oauthResponse ?? { status: 200, body: { access_token: `ya29.fake-${this.requests.length}`, expires_in: 3600, token_type: "Bearer" } };
    }
    if (r.method === "POST" && (m = r.path.match(/^\/play\/androidpublisher\/v3\/applications\/[^/]+\/purchases\/subscriptions\/[^/]+\/tokens\/(.+):acknowledge$/))) {
      const token = m[1]!;
      const scripted = this.playAck.get(token);
      if (scripted) return scripted;
      const s = this.play.get(token);
      if (!s || ("status" in s && typeof s.status === "number")) return { status: 404, body: { error: { code: 404, status: "NOT_FOUND" } } };
      (s as PlaySubscription).acknowledgementState = "ACKNOWLEDGEMENT_STATE_ACKNOWLEDGED";
      return { status: 200, body: {} };
    }
    if (r.method === "GET" && (m = r.path.match(/^\/play\/androidpublisher\/v3\/applications\/[^/]+\/purchases\/subscriptionsv2\/tokens\/(.+)$/))) {
      if (!this.play.has(m[1]!) && this.playFallback) {
        const made = this.playFallback(m[1]!);
        if (made) this.play.set(m[1]!, made);
      }
      const s = this.play.get(m[1]!);
      if (!s) return { status: 404, body: { error: { code: 404, status: "NOT_FOUND" } } };
      return "status" in s && typeof s.status === "number" ? (s as ScriptedResponse) : { status: 200, body: s };
    }
    if (r.method === "GET" && (m = r.path.match(/^\/appstore(-sandbox)?\/inApps\/v1\/subscriptions\/(.+)$/))) {
      const otid = m[2]!;
      const s = this.appstore.get(otid);
      if (!s) return { status: 404, body: { errorCode: 4040010, errorMessage: "Transaction id not found." } };
      if (!("productId" in s)) return s;
      return { status: 200, body: await this.statusBody(otid, s, m[1] ? "Sandbox" : "Production") };
    }
    return { status: 404, body: { error: "no fake for this route" } };
  }

  private async statusBody(otid: string, s: AppStoreSub, env: "Production" | "Sandbox"): Promise<unknown> {
    const now = Date.now();
    const signedTransactionInfo = await signJws(
      this.chain,
      transactionPayload({
        originalTransactionId: otid,
        productId: s.productId,
        bundleId: this.bundleId,
        environment: s.environment ?? env,
        expiresDate: s.expiresDate,
        signedDate: now,
        ...(s.revocationDate !== undefined ? { revocationDate: s.revocationDate } : {}),
      }),
    );
    const signedRenewalInfo = await signJws(this.chain, {
      originalTransactionId: otid,
      autoRenewProductId: s.productId,
      productId: s.productId,
      autoRenewStatus: s.autoRenewStatus ?? 1,
      signedDate: now,
      environment: env,
      ...(s.gracePeriodExpiresDate !== undefined ? { gracePeriodExpiresDate: s.gracePeriodExpiresDate } : {}),
    });
    return {
      environment: env,
      bundleId: this.bundleId,
      appAppleId: 1,
      data: [
        {
          subscriptionGroupIdentifier: "21000000",
          lastTransactions: [
            { originalTransactionId: "999999", status: 1, signedTransactionInfo: "unrelated", signedRenewalInfo: "unrelated" },
            { originalTransactionId: otid, status: s.status, signedTransactionInfo, signedRenewalInfo },
          ],
        },
      ],
    };
  }
}

/**
 * A `Fakes.playFallback` for the dev fake gateway: a token "fake-<push|hosted>-<minutes>-<rand>" becomes
 * an active, auto-renewing, unacknowledged subscription of that tier's product, first seen at the real
 * time and expiring `<minutes>` later. Any other unknown token stays unknown (404).
 */
export function fakePlayFallback(products: { push: string; hosted: string }, clock: () => number = Date.now): (token: string) => PlaySubscription | null {
  return (token) => {
    const m = token.match(FAKE_PLAY_TOKEN_RE);
    if (!m) return null;
    const start = clock();
    return {
      subscriptionState: "SUBSCRIPTION_STATE_ACTIVE",
      startTime: new Date(start).toISOString(),
      acknowledgementState: "ACKNOWLEDGEMENT_STATE_PENDING",
      lineItems: [
        {
          productId: m[1] === "hosted" ? products.hosted : products.push,
          expiryTime: new Date(start + Number(m[2]) * 60_000).toISOString(),
          autoRenewingPlan: { autoRenewEnabled: true },
        },
      ],
    };
  };
}
