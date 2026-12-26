// FCM HTTP v1: a data message carrying only the sealed payload. iOS devices never go through FCM.

import type { PushMessage, SendResult } from "./apns.ts";
import type { GoogleAuth } from "./google-oauth.ts";
import { GatewayError } from "./errors.ts";
import { deadline } from "./jwt.ts";

export type FcmConfig = { projectId: string; apiBase: string };

export class FcmSender {
  constructor(
    private readonly cfg: FcmConfig,
    private readonly auth: GoogleAuth,
    private readonly fetchFn: typeof fetch,
  ) {}

  async send(msg: PushMessage, now: number): Promise<SendResult> {
    let token: string;
    try {
      token = await this.auth.token(now);
    } catch (e) {
      return { ok: false, kind: "provider_error", detail: e instanceof GatewayError ? e.message : "Google OAuth failed" };
    }
    const android: Record<string, string> = { priority: "HIGH" };
    if (msg.collapseId !== undefined) android.collapse_key = msg.collapseId;
    const body = { message: { token: msg.deviceToken, data: { p: msg.sealedPayload }, android } };
    let res: Response;
    try {
      res = await this.fetchFn(`${this.cfg.apiBase}/v1/projects/${encodeURIComponent(this.cfg.projectId)}/messages:send`, {
        method: "POST",
        headers: { authorization: `Bearer ${token}`, "content-type": "application/json" },
        body: JSON.stringify(body),
        signal: deadline(),
      });
    } catch {
      // Never surface the transport exception: its message can carry request details.
      return { ok: false, kind: "provider_error", detail: "FCM unreachable" };
    }
    if (res.ok) {
      await res.body?.cancel();
      return { ok: true };
    }
    const err = ((await res.json().catch(() => ({}))) as { error?: { status?: string; details?: { errorCode?: string }[] } }).error;
    const codes = [err?.status, ...(err?.details ?? []).map((d) => d.errorCode)];
    if (res.status === 401) this.auth.clear();
    if (res.status === 404 || codes.includes("UNREGISTERED")) return { ok: false, kind: "device_gone", detail: "UNREGISTERED" };
    return { ok: false, kind: "provider_error", detail: `FCM answered ${res.status}${/^[A-Z_]{1,40}$/.test(err?.status ?? "") ? ` ${err!.status}` : ""}` };
  }
}
