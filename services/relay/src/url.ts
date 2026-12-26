// Relay URLs and origins (RELAY.md section 5): a line-by-line port of ottiri-protocol's
// ring/url.rs, including Rust's IPv4 and IPv6 parsing and printing, so a Roster's relayUrl is
// accepted and normalized the same way on both sides. testdata/ring/urls.json pins it.

export const MAX_RELAY_URL_LEN = 512;

export type RelayUrl = {
  tls: boolean;
  /** Lowercase; an IPv6 host in its canonical form, without brackets. */
  host: string;
  port: number;
  /** Empty, or starting with "/" and without a trailing "/". */
  path: string;
};

export class UrlError extends Error {}

function fail(why: string): never {
  throw new UrlError(`bad relay url: ${why}`);
}

function isGraphic(c: number): boolean {
  return c >= 0x21 && c <= 0x7e;
}

export function parseRelayUrl(s: string): RelayUrl {
  // Only printable ASCII is accepted, so the string's length is its byte length.
  if (s.length > MAX_RELAY_URL_LEN) fail("longer than 512 bytes");
  for (let i = 0; i < s.length; i++) if (!isGraphic(s.charCodeAt(i))) fail("not printable ASCII");
  const sep = s.indexOf("://");
  if (sep < 0) fail("no scheme");
  const scheme = s.slice(0, sep).toLowerCase();
  const rest = s.slice(sep + 3);
  let tls: boolean;
  if (scheme === "wss") tls = true;
  else if (scheme === "ws") tls = false;
  else fail("scheme is not wss or ws");
  if (/[?#]/.test(rest)) fail("query or fragment");
  if (/[\\%@]/.test(rest)) fail("backslash, percent escape or userinfo");
  const slash = rest.indexOf("/");
  const authority = slash < 0 ? rest : rest.slice(0, slash);
  let path = slash < 0 ? "" : rest.slice(slash);
  const [host, givenPort] = parseAuthority(authority);
  const port = givenPort ?? (tls ? 443 : 80);
  if (!tls && !isLoopback(host)) fail("ws:// is only allowed to a loopback host");
  path = path.replace(/\/+$/, "");
  for (const seg of path.split("/").slice(1)) {
    if (seg === "." || seg === "..") fail("dot segment in path");
    if (!/^[A-Za-z0-9\-._~!$&'()*+,;=:]*$/.test(seg)) fail("bad character in path");
  }
  if (path.includes("//")) fail("empty path segment");
  return { tls, host, port, path };
}

/** `scheme://host[:port]`: what a device signs and the Relay compares against. */
export function origin(u: RelayUrl): string {
  const scheme = u.tls ? "wss" : "ws";
  const host = u.host.includes(":") ? `[${u.host}]` : u.host;
  return u.port === (u.tls ? 443 : 80) ? `${scheme}://${host}` : `${scheme}://${host}:${u.port}`;
}

export function ringEndpoint(u: RelayUrl, ringId: string): string {
  return `${origin(u)}${u.path}/v1/ring/${ringId}`;
}

export function normalizeOrigin(relayUrl: string): string {
  return origin(parseRelayUrl(relayUrl));
}

/** Whether `s` is a valid Relay URL. */
export function isRelayUrl(s: string): boolean {
  try {
    parseRelayUrl(s);
    return true;
  } catch (e) {
    if (e instanceof UrlError) return false;
    throw e;
  }
}

function parseAuthority(a: string): [string, number | null] {
  let host: string;
  let port: string | null;
  if (a.startsWith("[")) {
    const close = a.indexOf("]");
    if (close < 0) fail("unclosed IPv6 bracket");
    const v6 = a.slice(1, close);
    const after = a.slice(close + 1);
    const segs = parseIpv6(v6);
    if (!segs) fail("bad IPv6 address");
    const text = formatIpv6(segs);
    // Rust prints IPv4-mapped addresses dotted, WHATWG URL in hex: refuse them.
    if (text.includes(".")) fail("IPv6 address with an embedded IPv4 address");
    if (after === "") port = null;
    else if (after.startsWith(":")) port = after.slice(1);
    else fail("junk after IPv6 host");
    host = text;
  } else {
    const colon = a.indexOf(":");
    const h = colon < 0 ? a : a.slice(0, colon);
    port = colon < 0 ? null : a.slice(colon + 1);
    host = parseName(h);
  }
  if (port === null) return [host, null];
  if (port.length === 0 || port.length > 5 || !/^[0-9]+$/.test(port)) fail("bad port");
  if (port.startsWith("0")) fail("port with a leading zero");
  const n = Number(port);
  if (n < 1 || n > 65535) fail("bad port");
  return [host, n];
}

function parseName(host: string): string {
  if (host.length === 0 || host.length > 253) fail("bad host length");
  host = host.toLowerCase();
  const labels = host.split(".");
  for (const l of labels) {
    const ok = l.length > 0 && l.length <= 63 && !l.startsWith("-") && !l.endsWith("-") && /^[a-z0-9-]+$/.test(l);
    if (!ok) fail("bad host name");
  }
  // WHATWG URL reads a host whose last label is numeric (or hex) as an IPv4 address in one of
  // several spellings; accept only the dotted quad, which both sides print the same.
  const last = labels[labels.length - 1]!;
  if (/^[0-9]+$/.test(last) || last.startsWith("0x")) {
    const ip = parseIpv4(host);
    if (!ip) fail("bad IPv4 address");
    if (ip.join(".") !== host) fail("non-canonical IPv4 address");
  }
  return host;
}

function isLoopback(host: string): boolean {
  if (host === "localhost") return true;
  const v4 = parseIpv4(host);
  if (v4) return v4[0] === 127;
  const v6 = parseIpv6(host);
  if (v6) return v6.every((g, i) => g === (i === 7 ? 1 : 0));
  return false;
}

// ---- Rust's core::net parser ---------------------------------------------------------------

class Cursor {
  i = 0;
  constructor(readonly s: string) {}

  atomically<T>(f: () => T | null): T | null {
    const at = this.i;
    const r = f();
    if (r === null) this.i = at;
    return r;
  }

  char(c: string): boolean {
    if (this.s[this.i] === c) {
      this.i++;
      return true;
    }
    return false;
  }

  /** Rust's read_number: every digit there is, 1 to `max` of them; a leading zero only alone unless `zeroPrefix`. */
  number(radix: 10 | 16, max: number, zeroPrefix: boolean): number | null {
    return this.atomically(() => {
      const re = radix === 10 ? /[0-9]/ : /[0-9A-Fa-f]/;
      let digits = "";
      while (this.i < this.s.length && re.test(this.s[this.i]!)) {
        digits += this.s[this.i];
        this.i++;
        if (digits.length > max) return null;
      }
      if (digits.length === 0) return null;
      if (!zeroPrefix && digits.length > 1 && digits.startsWith("0")) return null;
      return parseInt(digits, radix);
    });
  }

  separated<T>(sep: string, index: number, inner: () => T | null): T | null {
    return this.atomically(() => {
      if (index > 0 && !this.char(sep)) return null;
      return inner();
    });
  }

  ipv4(): number[] | null {
    return this.atomically(() => {
      const out: number[] = [];
      for (let i = 0; i < 4; i++) {
        const n = this.separated(".", i, () => this.number(10, 3, false));
        if (n === null || n > 255) return null;
        out.push(n);
      }
      return out;
    });
  }

  ipv6(): number[] | null {
    const readGroups = (groups: number[], limit: number): [number, boolean] => {
      for (let i = 0; i < limit; i++) {
        if (i < limit - 1) {
          const v4 = this.separated(":", i, () => this.ipv4());
          if (v4) {
            groups[i] = (v4[0]! << 8) | v4[1]!;
            groups[i + 1] = (v4[2]! << 8) | v4[3]!;
            return [i + 2, true];
          }
        }
        const g = this.separated(":", i, () => this.number(16, 4, true));
        if (g === null) return [i, false];
        groups[i] = g;
      }
      return [limit, false];
    };
    return this.atomically(() => {
      const head = [0, 0, 0, 0, 0, 0, 0, 0];
      const [headSize, headV4] = readGroups(head, 8);
      if (headSize === 8) return head;
      if (headV4) return null;
      if (!this.char(":") || !this.char(":")) return null;
      const tail = [0, 0, 0, 0, 0, 0, 0];
      const [tailSize] = readGroups(tail, 8 - (headSize + 1));
      for (let k = 0; k < tailSize; k++) head[8 - tailSize + k] = tail[k]!;
      return head;
    });
  }
}

function parseIpv4(s: string): number[] | null {
  const c = new Cursor(s);
  const r = c.ipv4();
  return r && c.i === s.length ? r : null;
}

function parseIpv6(s: string): number[] | null {
  const c = new Cursor(s);
  const r = c.ipv6();
  return r && c.i === s.length ? r : null;
}

/** Rust's Display for Ipv6Addr: RFC 5952, and IPv4-mapped addresses dotted. */
function formatIpv6(seg: number[]): string {
  if (seg.slice(0, 5).every((g) => g === 0) && seg[5] === 0xffff) {
    return `::ffff:${seg[6]! >> 8}.${seg[6]! & 0xff}.${seg[7]! >> 8}.${seg[7]! & 0xff}`;
  }
  let best = { start: 0, len: 0 };
  let cur = { start: 0, len: 0 };
  seg.forEach((g, i) => {
    if (g === 0) {
      if (cur.len === 0) cur.start = i;
      cur.len++;
      if (cur.len > best.len) best = { ...cur };
    } else cur = { start: 0, len: 0 };
  });
  const hex = (a: number[]) => a.map((g) => g.toString(16)).join(":");
  if (best.len > 1) return `${hex(seg.slice(0, best.start))}::${hex(seg.slice(best.start + best.len))}`;
  return hex(seg);
}
