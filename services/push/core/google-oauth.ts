// Google service-account OAuth (JWT bearer grant), used for the Play Developer API and FCM v1.
// The access token is cached per isolate until 60 s before it expires.

import { GatewayError } from "./errors.ts";
import { deadline, importRs256Pkcs8, signJwt, TimedCache } from "./jwt.ts";

export type ServiceAccount = { client_email: string; private_key: string; token_uri: string };

export function parseServiceAccount(json: string, what: string): ServiceAccount {
  const sa = JSON.parse(json) as Partial<ServiceAccount>;
  if (typeof sa.client_email !== "string" || typeof sa.private_key !== "string") throw new Error(`${what}: not a service-account JSON`);
  return { client_email: sa.client_email, private_key: sa.private_key, token_uri: sa.token_uri ?? "https://oauth2.googleapis.com/token" };
}

export class GoogleAuth {
  private readonly cache = new TimedCache<string>();
  private key: CryptoKey | null = null;

  constructor(
    private readonly sa: ServiceAccount,
    private readonly scope: string,
    private readonly fetchFn: typeof fetch,
  ) {}

  async token(now: number): Promise<string> {
    return this.cache.get(now, async () => {
      this.key ??= await importRs256Pkcs8(this.sa.private_key);
      const iat = Math.floor(now / 1000);
      const assertion = await signJwt(
        { alg: "RS256", typ: "JWT" },
        { iss: this.sa.client_email, scope: this.scope, aud: this.sa.token_uri, iat, exp: iat + 3600 },
        this.key,
      );
      let res: Response;
      try {
        res = await this.fetchFn(this.sa.token_uri, {
          method: "POST",
          headers: { "content-type": "application/x-www-form-urlencoded" },
          body: new URLSearchParams({ grant_type: "urn:ietf:params:oauth:grant-type:jwt-bearer", assertion }).toString(),
          signal: deadline(),
        });
      } catch {
        throw new GatewayError("provider_error", "Google OAuth unreachable");
      }
      if (!res.ok) throw new GatewayError("provider_error", `Google OAuth answered ${res.status}`);
      const body = (await res.json().catch(() => ({}))) as { access_token?: unknown; expires_in?: unknown };
      if (typeof body.access_token !== "string") throw new GatewayError("provider_error", "Google OAuth sent no access_token");
      const expiresIn = typeof body.expires_in === "number" ? body.expires_in : 3600;
      return { value: body.access_token, ttlMs: Math.max(0, expiresIn - 60) * 1000 };
    });
  }

  clear(): void {
    this.cache.clear();
  }
}
