// Strict JSON for frames and Roster payloads (RELAY.md section 2). JSON.parse keeps the last of
// two duplicate keys and reads 1e999 as Infinity, so the Relay reads JSON with this parser,
// which refuses, anywhere in the text (ignored fields included): a duplicate key at any depth,
// a lone UTF-16 surrogate escape, a number outside the finite double range, nesting deeper than
// 127 levels (the top-level object included), raw control characters in strings, and anything
// RFC 8259 does not allow. Numbers keep their lexeme, so integer fields can apply the rules of
// section 2 exactly as serde does.

/** A JSON number with the text it was written as. */
export class Num {
  constructor(
    readonly lexeme: string,
    readonly value: number,
  ) {}
}

export type JVal = null | boolean | string | Num | JVal[] | JObj;
/** An object without a prototype, so keys such as "__proto__" are ordinary keys. */
export type JObj = { [key: string]: JVal };

/** More than this many nested objects and arrays is refused (serde_json's recursion limit). */
export const MAX_DEPTH = 127;

export class JsonError extends Error {}

const fatalUtf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

/** UTF-8 bytes to text, refusing invalid UTF-8. A byte order mark is kept (and then refused). */
export function decodeUtf8(bytes: Uint8Array): string | null {
  try {
    return fatalUtf8.decode(bytes);
  } catch {
    return null;
  }
}

/** Parses `text` as one JSON object; throws JsonError on anything else. */
export function parseObject(text: string): JObj {
  const p = new Parser(text);
  p.ws();
  if (p.peek() !== 0x7b) throw new JsonError("not a JSON object");
  const v = p.value(0) as JObj;
  p.ws();
  if (p.i !== text.length) throw new JsonError("trailing characters");
  return v;
}

/** Like parseObject, or null. */
export function tryParseObject(text: string): JObj | null {
  try {
    return parseObject(text);
  } catch (e) {
    if (e instanceof JsonError) return null;
    throw e;
  }
}

/** Parses UTF-8 bytes as one strict JSON object, or null. */
export function parseObjectBytes(bytes: Uint8Array): JObj | null {
  const text = decodeUtf8(bytes);
  return text === null ? null : tryParseObject(text);
}

export function isObject(v: JVal | undefined): v is JObj {
  return typeof v === "object" && v !== null && !Array.isArray(v) && !(v instanceof Num);
}

export function has(o: JObj, key: string): boolean {
  return Object.prototype.hasOwnProperty.call(o, key);
}

export function get(o: JObj, key: string): JVal | undefined {
  return has(o, key) ? o[key] : undefined;
}

const NUM_RE = /-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?/y;

class Parser {
  i = 0;
  constructor(readonly s: string) {}

  peek(): number {
    return this.i < this.s.length ? this.s.charCodeAt(this.i) : -1;
  }

  ws(): void {
    const s = this.s;
    let i = this.i;
    for (;;) {
      const c = s.charCodeAt(i);
      if (c === 0x20 || c === 0x0a || c === 0x0d || c === 0x09) i++;
      else break;
    }
    this.i = i;
  }

  fail(why: string): never {
    throw new JsonError(`${why} at ${this.i}`);
  }

  value(depth: number): JVal {
    const c = this.peek();
    switch (c) {
      case 0x7b:
        return this.object(depth + 1);
      case 0x5b:
        return this.array(depth + 1);
      case 0x22:
        return this.string();
      case 0x74:
        return this.word("true", true);
      case 0x66:
        return this.word("false", false);
      case 0x6e:
        return this.word("null", null);
      default:
        if (c === 0x2d || (c >= 0x30 && c <= 0x39)) return this.number();
        return this.fail("unexpected character");
    }
  }

  word<T extends JVal>(w: string, v: T): T {
    if (!this.s.startsWith(w, this.i)) this.fail("bad literal");
    this.i += w.length;
    return v;
  }

  number(): Num {
    NUM_RE.lastIndex = this.i;
    const m = NUM_RE.exec(this.s);
    if (!m) return this.fail("bad number");
    const lexeme = m[0];
    this.i += lexeme.length;
    const value = Number(lexeme);
    if (!Number.isFinite(value)) this.fail("number out of range");
    return new Num(lexeme, value);
  }

  object(depth: number): JObj {
    if (depth > MAX_DEPTH) this.fail("nested too deeply");
    this.i++; // {
    const o: JObj = Object.create(null) as JObj;
    this.ws();
    if (this.peek() === 0x7d) {
      this.i++;
      return o;
    }
    for (;;) {
      this.ws();
      if (this.peek() !== 0x22) this.fail("expected a key");
      const k = this.string();
      if (has(o, k)) this.fail("duplicate key");
      this.ws();
      if (this.peek() !== 0x3a) this.fail("expected ':'");
      this.i++;
      this.ws();
      o[k] = this.value(depth);
      this.ws();
      const c = this.peek();
      this.i++;
      if (c === 0x2c) continue;
      if (c === 0x7d) return o;
      this.i--;
      this.fail("expected ',' or '}'");
    }
  }

  array(depth: number): JVal[] {
    if (depth > MAX_DEPTH) this.fail("nested too deeply");
    this.i++; // [
    const a: JVal[] = [];
    this.ws();
    if (this.peek() === 0x5d) {
      this.i++;
      return a;
    }
    for (;;) {
      this.ws();
      a.push(this.value(depth));
      this.ws();
      const c = this.peek();
      this.i++;
      if (c === 0x2c) continue;
      if (c === 0x5d) return a;
      this.i--;
      this.fail("expected ',' or ']'");
    }
  }

  string(): string {
    const s = this.s;
    let i = this.i + 1; // after the opening quote
    let out = "";
    let start = i;
    for (;;) {
      if (i >= s.length) this.fail("unterminated string");
      const c = s.charCodeAt(i);
      if (c === 0x22) {
        out += s.slice(start, i);
        this.i = i + 1;
        return out;
      }
      if (c < 0x20) {
        this.i = i;
        this.fail("control character in string");
      }
      if (c >= 0xd800 && c <= 0xdfff) {
        // Raw surrogates come only in pairs (UTF-16 of a supplementary character).
        const n = s.charCodeAt(i + 1);
        if (c <= 0xdbff && n >= 0xdc00 && n <= 0xdfff) {
          i += 2;
          continue;
        }
        this.i = i;
        this.fail("lone surrogate");
      }
      if (c !== 0x5c) {
        i++;
        continue;
      }
      out += s.slice(start, i);
      const e = s.charCodeAt(i + 1);
      i += 2;
      switch (e) {
        case 0x22:
          out += '"';
          break;
        case 0x5c:
          out += "\\";
          break;
        case 0x2f:
          out += "/";
          break;
        case 0x62:
          out += "\b";
          break;
        case 0x66:
          out += "\f";
          break;
        case 0x6e:
          out += "\n";
          break;
        case 0x72:
          out += "\r";
          break;
        case 0x74:
          out += "\t";
          break;
        case 0x75: {
          const u = this.hex4(i);
          i += 4;
          if (u >= 0xd800 && u <= 0xdbff) {
            // A lead surrogate must be followed by an escaped trail surrogate.
            if (s.charCodeAt(i) !== 0x5c || s.charCodeAt(i + 1) !== 0x75) {
              this.i = i;
              this.fail("lone surrogate escape");
            }
            const t = this.hex4(i + 2);
            if (t < 0xdc00 || t > 0xdfff) {
              this.i = i;
              this.fail("lone surrogate escape");
            }
            i += 6;
            out += String.fromCharCode(u, t);
          } else if (u >= 0xdc00 && u <= 0xdfff) {
            this.i = i;
            this.fail("lone surrogate escape");
          } else {
            out += String.fromCharCode(u);
          }
          break;
        }
        default:
          this.i = i - 1;
          this.fail("bad escape");
      }
      start = i;
    }
  }

  hex4(at: number): number {
    const h = this.s.slice(at, at + 4);
    if (!/^[0-9A-Fa-f]{4}$/.test(h)) {
      this.i = at;
      this.fail("bad \\u escape");
    }
    return parseInt(h, 16);
  }
}

// ---- Integers (section 2) ----------------------------------------------------------------

export const MAX_SAFE = Number.MAX_SAFE_INTEGER;
const U64_MAX = (1n << 64n) - 1n;
const U32_MAX = 0xffffffff;
const DIGITS = /^[0-9]+$/;

/**
 * How serde reads `v` as an unsigned integer: `safe` (0 to 2^53-1), `big` (2^53 to 2^64-1, a
 * u64 above the safe range), or `bad` (not a number, a sign, fraction or exponent, or above
 * 2^64-1).
 */
export function readU64(v: JVal | undefined): { kind: "safe"; n: number } | { kind: "big" } | { kind: "bad" } {
  if (!(v instanceof Num) || !DIGITS.test(v.lexeme)) return { kind: "bad" };
  if (v.value <= MAX_SAFE) return { kind: "safe", n: v.value };
  return BigInt(v.lexeme) <= U64_MAX ? { kind: "big" } : { kind: "bad" };
}

/** A u64 field as a number: exact up to 2^53-1, some unsafe integer above it, null when it is no u64. */
export function u64(v: JVal | undefined): number | null {
  return readU64(v).kind === "bad" ? null : (v as Num).value;
}

/** A u32 as serde reads it, or null. */
export function readU32(v: JVal | undefined): number | null {
  if (!(v instanceof Num) || !DIGITS.test(v.lexeme) || v.value > U32_MAX) return null;
  return v.value;
}

/** A wire integer (frames): digits only, at most 2^53-1; else null. */
export function readSafeInt(v: JVal | undefined): number | null {
  const r = readU64(v);
  return r.kind === "safe" ? r.n : null;
}

// ---- UTF-8 lengths -------------------------------------------------------------------------

/** The length of `s` in UTF-8 bytes. */
export function utf8Len(s: string): number {
  let n = s.length;
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c < 0x80) continue;
    if (c < 0x800) n += 1;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < s.length) {
      const d = s.charCodeAt(i + 1);
      if (d >= 0xdc00 && d <= 0xdfff) {
        n += 2; // 4 bytes for 2 code units
        i++;
      } else n += 2;
    } else n += 2;
  }
  return n;
}

/** Whether `s` is longer than `cap` UTF-8 bytes, without counting when it cannot be. */
export function overCap(s: string, cap: number): boolean {
  if (s.length > cap) return true;
  if (s.length * 3 <= cap) return false;
  return utf8Len(s) > cap;
}
