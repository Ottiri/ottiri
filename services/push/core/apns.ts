// APNs: token-based provider authentication (ES256 JWT, reused 40 min) and one alert push per request.
// The alert text is a placeholder; the Mobile's Notification Service Extension opens `p` and replaces it.

import type { ApnsEnv } from "./blob.ts";
import { deadline, importEs256Pkcs8, signJwt, TimedCache } from "./jwt.ts";

export type ApnsConfig = { teamId: string; keyId: string; privateKeyPem: string; topic: string; baseProd: string; baseDev: string };

export type SendResult = { ok: true } | { ok: false; kind: "device_gone" | "provider_error"; detail: string };

export type PushMessage = { deviceToken: string; sealedPayload: string; collapseId?: string };

const GONE_REASONS = new Set(["BadDeviceToken", "Unregistered", "DeviceTokenNotForTopic"]);

export class ApnsSender {
  private readonly token = new TimedCache<string>();
  private key: CryptoKey | null = null;

  constructor(
    private readonly cfg: ApnsConfig,
    private readonly fetchFn: typeof fetch,
  ) {}

  private async jwt(now: number): Promise<string> {
    return this.token.get(now, async () => {
      this.key ??= await importEs256Pkcs8(this.cfg.privateKeyPem);
      const value = await signJwt({ alg: "ES256", kid: this.cfg.keyId }, { iss: this.cfg.teamId, iat: Math.floor(now / 1000) }, this.key);
      return { value, ttlMs: 40 * 60 * 1000 };
    });
  }

  async send(msg: PushMessage, env: ApnsEnv, now: number): Promise<SendResult> {
    const base = env === "development" ? this.cfg.baseDev : this.cfg.baseProd;
    const headers: Record<string, string> = {
      authorization: `bearer ${await this.jwt(now)}`,
      "apns-topic": this.cfg.topic,
      "apns-push-type": "alert",
      "apns-priority": "10",
      "apns-expiration": String(Math.floor(now / 1000) + 3600),
      "content-type": "application/json",
    };
    if (msg.collapseId !== undefined) headers["apns-collapse-id"] = msg.collapseId;
    const body = { aps: { alert: { title: "Ottiri", body: "Agent update" }, "mutable-content": 1 }, p: msg.sealedPayload };
    let res: Response;
    try {
      res = await this.fetchFn(`${base}/3/device/${encodeURIComponent(msg.deviceToken)}`, { method: "POST", headers, body: JSON.stringify(body), signal: deadline() });
    } catch {
      // Never surface the transport exception: its message can carry the URL, i.e. the device token.
      return { ok: false, kind: "provider_error", detail: "APNs unreachable" };
    }
    if (res.ok) {
      await res.body?.cancel();
      return { ok: true };
    }
    const reason = ((await res.json().catch(() => ({}))) as { reason?: string }).reason ?? "";
    if (res.status === 403 && reason === "ExpiredProviderToken") this.token.clear();
    if (res.status === 410 || (res.status === 400 && GONE_REASONS.has(reason))) return { ok: false, kind: "device_gone", detail: GONE_REASONS.has(reason) ? reason : "Unregistered" };
    return { ok: false, kind: "provider_error", detail: `APNs answered ${res.status}${/^[A-Za-z]{1,40}$/.test(reason) ? ` ${reason}` : ""}` };
  }
}
