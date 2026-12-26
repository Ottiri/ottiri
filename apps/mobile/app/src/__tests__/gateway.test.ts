import { GatewayClient, GatewayError, gatewayUrlAllowed, type FetchLike } from '../gateway/gateway';
import { GATEWAY_PUBLIC_KEY, GATEWAY_PUBLIC_KEY_PLACEHOLDER, gatewayConfig } from '../gateway/config';

type Call = { url: string; init: Parameters<FetchLike>[1] };

function fake(status: number, body: unknown): { f: FetchLike; calls: Call[] } {
  const calls: Call[] = [];
  const f: FetchLike = async (url, init) => {
    calls.push({ url, init });
    return { status, text: async () => (typeof body === 'string' ? body : JSON.stringify(body)) };
  };
  return { f, calls };
}

const HOSTED = { ringId: 'ring-1', token: 'oet1.a.b', expiresAt: 1_800_000_000 };
const ok = { ref: 'grant:ring:ring-1', tier: 'hosted', entitledUntil: 1_900_000_000, hosted: HOSTED };
/** A signed registration as the Rust core hands it over. */
const signed = (rosters: string[] = ['oro1.a', 'oro1.b']) => ({ request: 'eyJ2IjoyfQ', signKey: 'key', sig: 'sig', rosters });

describe('GatewayClient', () => {
  it('posts the signed body to /v2/register, as it is', async () => {
    const { f, calls } = fake(200, ok);
    const g = new GatewayClient(f, 'https://gw.example/');
    const r = await g.register({ ...signed(), ringId: 'not-sent' } as ReturnType<typeof signed>);
    expect(r).toEqual({ own: { ref: 'grant:ring:ring-1', tier: 'hosted', entitledUntil: 1_900_000_000 }, hosted: HOSTED });
    expect(calls[0]!.url).toBe('https://gw.example/v2/register');
    expect(calls[0]!.init.method).toBe('POST');
    // Exactly the four fields the gateway's strict parser takes.
    expect(JSON.parse(calls[0]!.init.body)).toEqual(signed());
  });

  it('carries a Roster chain of several hundred KiB', async () => {
    const { f, calls } = fake(200, ok);
    const rosters = Array.from({ length: 300 }, (_, i) => `oro1.${String(i).padStart(4, '0')}.${'r'.repeat(3000)}`);
    await new GatewayClient(f, 'https://gw.example').register(signed(rosters));
    expect(calls[0]!.init.body.length).toBeGreaterThan(900_000);
    expect(JSON.parse(calls[0]!.init.body).rosters).toEqual(rosters);
  });

  it('reads the push blob with its own expiry and drops the dates of a store', async () => {
    const { f } = fake(200, {
      ...ok,
      hosted: null,
      pushBlob: 'opb1.z',
      pushBlobExpiresAt: 1_850_000_000,
      subscription: { expiresAt: 1_900_000_000, autoRenew: false },
    });
    const r = await new GatewayClient(f, 'https://gw.example').register(signed());
    expect(r).toEqual({
      own: { ref: 'grant:ring:ring-1', tier: 'hosted', entitledUntil: 1_900_000_000 },
      hosted: null,
      pushBlob: 'opb1.z',
      pushBlobExpiresAt: 1_850_000_000,
    });
  });

  it("a renewal of the Ring's pass answers the pass and nothing about this phone", async () => {
    const { f } = fake(200, { hosted: HOSTED });
    const r = await new GatewayClient(f, 'https://gw.example').register(signed());
    expect(r).toEqual({ hosted: HOSTED });
    // A blob beside it would not be this phone's: never taken.
    const { f: f2 } = fake(200, { hosted: HOSTED, pushBlob: 'opb1.z', pushBlobExpiresAt: 5 });
    expect(await new GatewayClient(f2, 'https://gw.example').register(signed())).toEqual({ hosted: HOSTED });
  });

  it('an answer of another shape is bad_response (a v1 answer included)', async () => {
    const bad = async (body: unknown) =>
      new GatewayClient(fake(200, body).f, 'https://gw.example').register(signed()).catch((x: unknown) => x);
    for (const body of [
      { entitlementToken: 'oet1.a.b', tier: 'hosted', expiresAt: 1 },
      {},
      { hosted: null },
      { ref: 'grant:ring:ring-1', tier: 'gold', entitledUntil: 1, hosted: null },
      { ref: 'grant:ring:ring-1', tier: 'push', hosted: null },
      { ...ok, hosted: { ringId: 'r', token: 7, expiresAt: 1 } },
      { ...ok, hosted: 'oet1.a.b' },
    ]) {
      expect(await bad(body)).toMatchObject({ code: 'bad_response', status: 200 });
    }
  });

  it('takes Retry-After from the header, bounded, and ignores what it cannot read', async () => {
    const refusal = (after: string | null) => new GatewayClient(async () => ({
      status: 429, headers: { get: (n: string) => (n === 'retry-after' ? after : null) },
      text: async () => JSON.stringify({ error: { code: 'rate_limited', message: 'm' } }),
    }), 'https://gw.example').register(signed()).catch((x: unknown) => x);
    expect(await refusal('60')).toMatchObject({ code: 'rate_limited', status: 429, retryAfterS: 60 });
    expect(await refusal('999999')).toMatchObject({ retryAfterS: 3600 });
    for (const v of [null, 'Fri, 25 Dec 2026 00:00:00 GMT', '-5']) expect(((await refusal(v)) as GatewayError).retryAfterS).toBeUndefined();
  });

  it('parses the error code, its status and resetAt', async () => {
    const refusal = async (status: number, body: unknown) =>
      new GatewayClient(fake(status, body).f, 'https://gw.example').register(signed()).catch((x: unknown) => x);
    const e = await refusal(429, { error: { code: 'attempts_exceeded', message: 'm', resetAt: 1_900_000_000 } });
    expect(e).toBeInstanceOf(GatewayError);
    expect(e).toMatchObject({ code: 'attempts_exceeded', status: 429, resetAt: 1_900_000_000 });
    for (const [status, code] of [
      [402, 'subscription_inactive'],
      [409, 'roster_stale'],
      [409, 'roster_conflict'],
      [403, 'not_a_member'],
      [403, 'platform_mismatch'],
      [403, 'ring_not_credited'],
      [401, 'request_expired'],
      [401, 'signature_invalid'],
      [409, 'registration_superseded'],
      [413, 'payload_too_large'],
    ] as const) {
      expect(await refusal(status, { error: { code, message: 'm', pinned: { version: 3, hash: 'h' } } })).toMatchObject({ code, status });
    }
    expect(await refusal(502, '<html>bad gateway</html>')).toMatchObject({ code: 'provider_error' });
    expect(await refusal(404, '<html>not here</html>')).toMatchObject({ code: 'bad_response' });
  });

  it('turns a failure or a timeout into network', async () => {
    const down: FetchLike = async () => {
      throw new TypeError('Network request failed');
    };
    await expect(new GatewayClient(down, 'https://gw.example').register(signed())).rejects.toMatchObject({ code: 'network' });
    const hang: FetchLike = (_u, init) =>
      new Promise((_, reject) => init.signal.addEventListener('abort', () => reject(new Error('aborted'))));
    await expect(new GatewayClient(hang, 'https://gw.example', 20).register(signed())).rejects.toMatchObject({
      code: 'network',
      message: 'timed out',
    });
  });

  it('refuses a URL that is not https or loopback http', () => {
    expect(gatewayUrlAllowed('https://push.example')).toBe(true);
    expect(gatewayUrlAllowed('http://127.0.0.1:47830')).toBe(true);
    expect(gatewayUrlAllowed('http://localhost:47830')).toBe(true);
    expect(gatewayUrlAllowed('http://[::1]:47830')).toBe(true);
    expect(gatewayUrlAllowed('http://push.example')).toBe(false);
    expect(gatewayUrlAllowed('http://10.0.2.2:47830')).toBe(false);
    expect(gatewayUrlAllowed('ftp://x')).toBe(false);
    expect(gatewayUrlAllowed('https://u:p@x')).toBe(false);
    expect(() => new GatewayClient(fake(200, ok).f, 'http://evil.example')).toThrow();
  });

  it('config: placeholders, overrides and the URL rule', () => {
    expect(gatewayConfig({})).toEqual({
      gatewayUrl: 'https://push.ottiri.com',
      // The gateway's key is not made yet: no key is better than one that is not Ottiri's.
      gatewayKeys: GATEWAY_PUBLIC_KEY === GATEWAY_PUBLIC_KEY_PLACEHOLDER ? [] : [GATEWAY_PUBLIC_KEY],
    });
    expect(GATEWAY_PUBLIC_KEY === GATEWAY_PUBLIC_KEY_PLACEHOLDER || /^[A-Za-z0-9_-]{43}$/.test(GATEWAY_PUBLIC_KEY)).toBe(true);
    expect(
      gatewayConfig({
        EXPO_PUBLIC_GATEWAY_URL: 'http://127.0.0.1:47830',
        EXPO_PUBLIC_GATEWAY_KEYS: 'k1, k2',
        EXPO_PUBLIC_HOSTED_RELAY_URL: 'ws://127.0.0.1:47821',
      }),
    ).toEqual({
      gatewayUrl: 'http://127.0.0.1:47830',
      gatewayKeys: ['k1', 'k2'],
      hostedRelayUrl: 'ws://127.0.0.1:47821',
    });
    expect(gatewayConfig({ EXPO_PUBLIC_GATEWAY_URL: 'http://gw.example' }).gatewayUrl).toBeNull();
  });
});
