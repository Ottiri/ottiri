// A minimal DER reader for the one certificate shape Apple's StoreKit chain uses: X.509 v3 with
// ECDSA keys (P-256/P-384) signed with ecdsa-with-SHA256/384. It is deliberately narrow; anything
// outside that shape is rejected. The chain is validated against a pinned root by byte equality.

export type Tlv = { tag: number; start: number; headerLen: number; len: number; end: number; bytes: Uint8Array<ArrayBuffer> };

export class DerError extends Error {}

export function readTlv(buf: Uint8Array<ArrayBuffer>, pos: number): Tlv {
  if (pos + 2 > buf.length) throw new DerError("truncated");
  const tag = buf[pos]!;
  if ((tag & 0x1f) === 0x1f) throw new DerError("high tag numbers unsupported");
  let len = buf[pos + 1]!;
  let headerLen = 2;
  if (len & 0x80) {
    const n = len & 0x7f;
    if (n === 0 || n > 4) throw new DerError("bad length");
    if (pos + 2 + n > buf.length) throw new DerError("truncated");
    len = 0;
    for (let i = 0; i < n; i++) len = len * 256 + buf[pos + 2 + i]!;
    if (len < 0x80 || (n > 1 && buf[pos + 2] === 0)) throw new DerError("non-minimal length");
    headerLen += n;
  }
  const end = pos + headerLen + len;
  if (end > buf.length) throw new DerError("truncated");
  return { tag, start: pos, headerLen, len, end, bytes: buf.subarray(pos, end) as Uint8Array<ArrayBuffer> };
}

export function contents(buf: Uint8Array<ArrayBuffer>, t: Tlv): Uint8Array<ArrayBuffer> {
  return buf.subarray(t.start + t.headerLen, t.end) as Uint8Array<ArrayBuffer>;
}

/** Children of a constructed TLV. */
export function children(buf: Uint8Array<ArrayBuffer>, t: Tlv): Tlv[] {
  if (!(t.tag & 0x20)) throw new DerError("not constructed");
  const out: Tlv[] = [];
  let p = t.start + t.headerLen;
  while (p < t.end) {
    const c = readTlv(buf, p);
    if (c.end > t.end) throw new DerError("child overruns parent");
    out.push(c);
    p = c.end;
  }
  return out;
}

function expect(t: Tlv | undefined, tag: number, what: string): Tlv {
  if (!t || t.tag !== tag) throw new DerError(`expected ${what}`);
  return t;
}

export function decodeOid(b: Uint8Array): string {
  if (b.length === 0) throw new DerError("empty OID");
  const parts: number[] = [];
  let v = 0;
  for (let i = 0; i < b.length; i++) {
    v = v * 128 + (b[i]! & 0x7f);
    if (!(b[i]! & 0x80)) {
      if (parts.length === 0) {
        const first = v < 80 ? Math.floor(v / 40) : 2;
        parts.push(first, v - first * 40);
      } else parts.push(v);
      v = 0;
    } else if (i === b.length - 1) throw new DerError("truncated OID");
  }
  return parts.join(".");
}

function decodeTime(buf: Uint8Array<ArrayBuffer>, t: Tlv): number {
  const s = new TextDecoder().decode(contents(buf, t));
  let m: RegExpMatchArray | null;
  if (t.tag === 0x17 && (m = s.match(/^(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})Z$/))) {
    const yy = Number(m[1]);
    return Date.UTC(yy < 50 ? 2000 + yy : 1900 + yy, Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6]));
  }
  if (t.tag === 0x18 && (m = s.match(/^(\d{4})(\d{2})(\d{2})(\d{2})(\d{2})(\d{2})Z$/))) {
    return Date.UTC(Number(m[1]), Number(m[2]) - 1, Number(m[3]), Number(m[4]), Number(m[5]), Number(m[6]));
  }
  throw new DerError("bad time");
}

export const OID = {
  ecPublicKey: "1.2.840.10045.2.1",
  p256: "1.2.840.10045.3.1.7",
  p384: "1.3.132.0.34",
  ecdsaSha256: "1.2.840.10045.4.3.2",
  ecdsaSha384: "1.2.840.10045.4.3.3",
  basicConstraints: "2.5.29.19",
} as const;

export type Certificate = {
  der: Uint8Array<ArrayBuffer>;
  tbs: Uint8Array<ArrayBuffer>;
  sigAlg: "SHA-256" | "SHA-384";
  /** DER-encoded ECDSA-Sig-Value. */
  signature: Uint8Array<ArrayBuffer>;
  issuer: Uint8Array<ArrayBuffer>;
  subject: Uint8Array<ArrayBuffer>;
  notBefore: number;
  notAfter: number;
  spki: Uint8Array<ArrayBuffer>;
  curve: "P-256" | "P-384";
  isCA: boolean;
  extensionOids: string[];
};

export function parseCertificate(der: Uint8Array<ArrayBuffer>): Certificate {
  const top = expect(readTlv(der, 0), 0x30, "Certificate");
  if (top.end !== der.length) throw new DerError("trailing data");
  const [tbsT, algT, sigT, ...rest] = children(der, top);
  if (rest.length) throw new DerError("extra fields");
  expect(tbsT, 0x30, "tbsCertificate");
  const sigAlgOid = decodeOid(contents(der, expect(children(der, expect(algT, 0x30, "signatureAlgorithm"))[0], 0x06, "OID")));
  const sigAlg = sigAlgOid === OID.ecdsaSha256 ? "SHA-256" : sigAlgOid === OID.ecdsaSha384 ? "SHA-384" : null;
  if (!sigAlg) throw new DerError(`unsupported signature algorithm ${sigAlgOid}`);
  const sigBits = contents(der, expect(sigT, 0x03, "signatureValue"));
  if (sigBits[0] !== 0) throw new DerError("unused bits in signature");

  const f = children(der, tbsT!);
  let i = 0;
  if (f[i]?.tag === 0xa0) i++; // [0] version
  expect(f[i++], 0x02, "serialNumber");
  const innerAlg = expect(f[i++], 0x30, "signature");
  if (!bytesEq(innerAlg.bytes, algT!.bytes)) throw new DerError("signature algorithm mismatch");
  const issuer = expect(f[i++], 0x30, "issuer");
  const validity = children(der, expect(f[i++], 0x30, "validity"));
  const subject = expect(f[i++], 0x30, "subject");
  const spkiT = expect(f[i++], 0x30, "subjectPublicKeyInfo");
  const spkiAlg = children(der, expect(children(der, spkiT)[0], 0x30, "AlgorithmIdentifier"));
  if (decodeOid(contents(der, expect(spkiAlg[0], 0x06, "OID"))) !== OID.ecPublicKey) throw new DerError("not an EC key");
  const curveOid = decodeOid(contents(der, expect(spkiAlg[1], 0x06, "curve OID")));
  const curve = curveOid === OID.p256 ? "P-256" : curveOid === OID.p384 ? "P-384" : null;
  if (!curve) throw new DerError(`unsupported curve ${curveOid}`);

  let isCA = false;
  const extensionOids: string[] = [];
  for (; i < f.length; i++) {
    const t = f[i]!;
    if (t.tag !== 0xa3) continue; // [1]/[2] unique ids are ignored
    const exts = children(der, expect(children(der, t)[0], 0x30, "Extensions"));
    for (const e of exts) {
      const parts = children(der, expect(e, 0x30, "Extension"));
      const oid = decodeOid(contents(der, expect(parts[0], 0x06, "extnID")));
      extensionOids.push(oid);
      const value = parts[parts.length - 1]!;
      expect(value, 0x04, "extnValue");
      if (oid === OID.basicConstraints) {
        const inner = contents(der, value);
        const bc = children(inner, expect(readTlv(inner, 0), 0x30, "BasicConstraints"));
        if (bc[0]?.tag === 0x01) isCA = contents(inner, bc[0])[0] === 0xff;
      }
    }
  }
  return {
    der,
    tbs: tbsT!.bytes,
    sigAlg,
    signature: sigBits.subarray(1) as Uint8Array<ArrayBuffer>,
    issuer: issuer.bytes,
    subject: subject.bytes,
    notBefore: decodeTime(der, expect(validity[0], validity[0]?.tag === 0x18 ? 0x18 : 0x17, "notBefore")),
    notAfter: decodeTime(der, expect(validity[1], validity[1]?.tag === 0x18 ? 0x18 : 0x17, "notAfter")),
    spki: spkiT.bytes,
    curve,
    isCA,
    extensionOids,
  };
}

function bytesEq(a: Uint8Array, b: Uint8Array): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) if (a[i] !== b[i]) return false;
  return true;
}

/** ECDSA-Sig-Value (DER SEQUENCE of two INTEGERs) to the fixed-size r||s that WebCrypto verifies. */
export function ecdsaDerToRaw(sig: Uint8Array<ArrayBuffer>, size: number): Uint8Array<ArrayBuffer> {
  const seq = expect(readTlv(sig, 0), 0x30, "ECDSA-Sig-Value");
  if (seq.end !== sig.length) throw new DerError("trailing data");
  const [r, s, ...rest] = children(sig, seq);
  if (rest.length) throw new DerError("extra fields");
  const out = new Uint8Array(size * 2);
  [expect(r, 0x02, "r"), expect(s, 0x02, "s")].forEach((t, k) => {
    let v = contents(sig, t);
    while (v.length > 1 && v[0] === 0) v = v.subarray(1) as Uint8Array<ArrayBuffer>;
    if (v.length > size) throw new DerError("integer too large");
    out.set(v, k * size + size - v.length);
  });
  return out;
}
