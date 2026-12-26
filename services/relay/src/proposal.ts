// Frozen, pre-enrollment metadata only. A grant is neither membership nor a trust anchor.
import { encode, decodeArray } from "./b64.ts";
import { type Authed, type PreAuth, type ProposalReader, type RingCore, type Sock, OPEN } from "./core.ts";
import { consentWindow, MAX_CLOCK_SKEW_SECS, pairingConsentContext, verifyEnrollProposal } from "./membership.ts";
import { parseUnverified, MAX_ROSTER_TOKEN, ROSTER_PREFIX } from "./roster.ts";
import { chunkTokens } from "./staging.ts";
import { sha256 } from "./sha256.ts";
import { utf8Len } from "./json.ts";
import * as w from "./wire.ts";
export type ProposalBinding = {
    ringId: string;
    relayUrl: string;
    operation: string;
    head: string;
    version: number;
    guest: string;
    context: string;
    expiresAt: number;
};
export type ProposalHandle = ProposalBinding & {
    grant: string;
    resource: string;
};
export type CreateProposal = {
    t: "proposal.create";
    id: number;
    operation: string;
    head: string;
    guest: string;
    context: string;
    expiresAt: number;
    proposal: string;
};
export type ReadProposal = {
    t: "proposal.read";
    handle: ProposalHandle;
    sig: Uint8Array<ArrayBuffer>;
};
export type ProposalFrame = CreateProposal | ReadProposal | {
    t: "proposal.get";
    cursor: number;
} | {
    t: "proposal.cancel";
    grant: string;
    id: number;
};
type Cut = [
    number,
    number
]; // inclusive first and exclusive last chain indices
export type Grant = {
    handle: ProposalHandle;
    creator: string;
    gen: number;
    cuts: Cut[];
    bytes: number;
    stored: number;
    cursor: number;
    responses: number;
    sent: number;
};
const approver = (role: string | undefined) => role === "desktop" || role === "mobile";
const bytes = (s: string) => new TextEncoder().encode(s) as Uint8Array<ArrayBuffer>;
const digest = (s: string) => encode(sha256(bytes(s)));
const key = (id: string) => `proposal:${id}`;
const dataKey = (id: string) => `proposal-data/${id}/00000000`;
export function readMessage(h: ProposalHandle, origin: string, nonce: string): Uint8Array<ArrayBuffer> {
    return bytes(["ottiri-proposal-read-v1", origin, h.ringId, h.relayUrl, h.grant, h.resource, h.operation,
        h.head, h.version, h.guest, h.context, h.expiresAt, nonce].join("\n"));
}
export function sameHandle(a: ProposalHandle, b: ProposalHandle): boolean {
    return (["ringId", "relayUrl", "operation", "head", "version", "guest", "context", "expiresAt", "grant", "resource"] as const).every(k => a[k] === b[k]);
}
/** Candidate includes the final completed token, not merely its unsigned payload. */
export function candidateFits(chainBytes: number, completedTokenBytes: number, predecessorVersions: number): boolean {
    return completedTokenBytes <= MAX_ROSTER_TOKEN && predecessorVersions < 4096
        && chainBytes + completedTokenBytes <= w.MAX_CANDIDATE_BYTES;
}
export function storageFits(grants: Pick<Grant, "stored">[], stored: number, limits: {
    stored: number;
    chunks: number;
}): boolean {
    return grants.length < 64 && grants.reduce((n, g) => n + g.stored, stored) <= limits.stored
        && 2 * grants.length + 2 <= limits.chunks;
}
export class Proposals<S extends Sock> {
    constructor(readonly core: RingCore<S>) { }
    all(): Grant[] { return [...this.core.kv.list<Grant>({ prefix: "proposal:" })].map(([, g]) => g); }
    get(id: string): Grant | undefined { return this.core.kv.get<Grant>(key(id)); }
    drop(g: Grant): void {
        this.core.kv.delete(key(g.handle.grant));
        this.core.kv.delete(dataKey(g.handle.grant));
        for (const ws of this.core.host.sockets()) {
            const a = ws.deserializeAttachment() as ProposalReader | null;
            if (a?.p === "proposal" && !a.closing && a.grant === g.handle.grant)
                this.core.closeSocket(ws, a, w.CLOSE.REFUSED);
        }
    }
    valid(g: Grant): boolean {
        const c = this.core, h = c.head, i = c.index.get(g.creator), a = i?.ws.deserializeAttachment() as Authed | null;
        return !!h && h.hash() === g.handle.head && c.host.now() < g.handle.expiresAt * 1000
            && h.roster.relayUrl === g.handle.relayUrl
            && approver(h.member(g.creator)?.role) && !!i && i.gen === g.gen
            && i.ws.readyState === OPEN && a?.p === "auth" && !a.closing && a.gen === g.gen;
    }
    sweep(): number[] {
        const live: number[] = [];
        for (const g of this.all()) {
            if (!this.valid(g))
                this.drop(g);
            else
                live.push(g.handle.expiresAt * 1000);
        }
        return live;
    }
    cancel(ws: S, a: Authed, id: number, grant: string): void {
        const g = this.get(grant);
        if (!g || g.creator !== a.key || g.gen !== a.gen)
            return this.core.send(ws, w.error("bad_request", { id }));
        this.drop(g);
        this.core.send(ws, w.ok(id));
    }
    create(ws: S, a: Authed, f: CreateProposal): void {
        const c = this.core;
        this.sweep();
        const h = c.head;
        const bad = (detail: string) => c.send(ws, w.error("roster_invalid", { id: f.id, detail }));
        if (!c.stillCurrent(ws, a) || !h)
            return;
        // The approver is a Desktop or a phone. A Daemon never creates a proposal.
        if (!approver(h.member(a.key)?.role))
            return bad("authority");
        // The intent's expiry is the joining machine's stamp: at most 600 s ahead of its clock,
        // which may run MAX_CLOCK_SKEW_SECS ahead of the Relay's. Already past here: expired.
        if (f.head !== h.hash() || f.expiresAt <= c.nowSec() || f.expiresAt - c.nowSec() > 600 + MAX_CLOCK_SKEW_SECS || h.version >= 4096)
            return bad("bounds");
        // Parse the unsigned JSON honestly as unsigned data. A synthetic outer signature is
        // used ONLY to share structural decoding, never signature verification or admission.
        const token = `${ROSTER_PREFIX}${encode(bytes(f.proposal))}.${encode(new Uint8Array(64))}`;
        const p = parseUnverified(token, c.isKey);
        if (!p.ok)
            return bad(p.code);
        const r = p.value.roster, m = r.membership, change = m.change;
        if (change.type !== "enroll" || change.proofs.length || r.signedBy !== a.key || r.ringId !== h.roster.ringId
            || r.relayUrl !== h.roster.relayUrl || r.version !== h.version + 1 || r.prev !== h.hash()
            // issuedAt is the approver's clock: within the skew of the Relay's, and the intent's
            // expiry (the joiner's clock) within the consent window of it (Rust
            // `proposal_within_operation` and `consent_window`).
            || r.issuedAt > c.nowSec() + MAX_CLOCK_SKEW_SECS || !consentWindow(r.issuedAt, f.expiresAt))
            return bad("proposal");
        const u = m.enrollments.find(e => e.id === change.enrollmentId);
        // The guest is the unit's principal: a Computer's Desktop, a standalone Daemon or a phone.
        const principal: Record<string, string> = { computer: "desktop", daemon: "daemon", mobile: "mobile" };
        if (!u || !(u.kind in principal) || !u.members.includes(f.guest)
            || r.members.find(x => x.signKey === f.guest)?.role !== principal[u.kind])
            return bad("guest");
        if (!verifyEnrollProposal(h, r))
            return bad("transition");
        const context = pairingConsentContext(r, decodeArray(f.context, 32)!);
        // Reserve the real encoded completed proofs AND outer signature, not an arbitrary
        // smaller legal-token cap. The unsigned bytes themselves remain frozen unchanged.
        const completed = JSON.parse(f.proposal) as Record<string, unknown>;
        const reserved = structuredClone(m);
        if (reserved.change.type !== "enroll") return bad("proposal");
        reserved.change.proofs = u.members.map(key => ({key,expiresAt:f.expiresAt,context,signature:"A".repeat(86)}));
        completed.membership = reserved;
        const completedLen = utf8Len(`${ROSTER_PREFIX}${encode(bytes(JSON.stringify(completed)))}.${encode(new Uint8Array(64))}`);
        if (completedLen > MAX_ROSTER_TOKEN)
            return bad("too_large");
        const tokens: string[] = [];
        let candidate = completedLen;
        for (let v = 1; v <= h.version; v++) {
            const t = c.kv.get<string>(`roster:${v}`)!;
            tokens.push(t);
            candidate += utf8Len(t);
        }
        if (!candidateFits(candidate - completedLen, completedLen, h.version))
            return bad("too_large");
        const handle: ProposalHandle = { ringId: r.ringId, relayUrl: r.relayUrl, operation: f.operation, head: f.head,
            version: h.version, guest: f.guest, context: f.context, expiresAt: f.expiresAt, grant: encode(c.host.random(32)), resource: "" };
        // Fixed cuts leave ample room for the bounded manifest and descriptor, even with 4096
        // versions. Every actual serialized response is also checked before send.
        const cuts: Cut[] = [];
        let first = 0, length = 0;
        tokens.forEach((t, i) => { if (length + t.length + 3 > 768 * 1024) {
            cuts.push([first, i]);
            first = i;
            length = 0;
        } length += t.length + 3; });
        cuts.push([first, tokens.length]);
        const resource = JSON.stringify({ chain: tokens, proposal: f.proposal, pages: cuts });
        handle.resource = digest(resource);
        const chunks = chunkTokens([f.proposal]);
        if (chunks.length !== 1 || utf8Len(chunks[0]!) > w.MAX_STAGE_CHUNK)
            return bad("too_large");
        const g: Grant = { handle, creator: a.key, gen: a.gen, cuts, bytes: utf8Len(resource), stored: 0, cursor: 0, responses: 0, sent: 0 };
        // Reserve maximal accounting-number widths so cursor updates cannot increase storage.
        g.stored = utf8Len(chunks[0]!) + utf8Len(JSON.stringify({ ...g, stored: Number.MAX_SAFE_INTEGER, cursor: 4096, responses: 8192, sent: 2 * w.MAX_STAGE_BYTES }));
        const all = this.all();
        if (!storageFits(all, g.stored, c.limits) || all.some(x => x.creator === a.key || x.handle.guest === f.guest || x.handle.operation === f.operation))
            return c.send(ws, w.error("too_many", { id: f.id }));
        c.kv.put(dataKey(handle.grant), chunks[0]);
        c.kv.put(key(handle.grant), g);
        c.send(ws, JSON.stringify({ t: "proposal.created", id: f.id, handle }));
        c.reschedule();
    }
    async read(ws: S, a0: PreAuth, f: ReadProposal): Promise<void> {
        const c = this.core, g0 = this.get(f.handle.grant);
        const valid = !!g0 && sameHandle(g0.handle, f.handle) && await c.verifierFor(ws)(f.handle.guest, readMessage(f.handle, a0.origin, a0.nonce), f.sig);
        const a = c.stillPre(ws, a0.cid);
        if (!a)
            return;
        const g = this.get(f.handle.grant);
        if (!valid || !g || !sameHandle(g.handle, f.handle) || !this.valid(g) || c.host.now() >= a.deadline || a.m.versions || a.cleanup)
            return c.refuse(ws, a, "bad_signature", w.CLOSE.REFUSED);
        if (!c.quotaAllows(ws, a, { ok: true, frame: f }))
            return;
        c.flushQuota();
        const reader: ProposalReader = { p: "proposal", grant: g.handle.grant };
        // No key generation, member index or presence touches. Simultaneous reader admission
        // is serialized and rejects a second socket; reconnect only after the previous closes.
        if (c.host.sockets().some(s => { const x = s.deserializeAttachment() as ProposalReader | null; return s !== ws && s.readyState === OPEN && x?.p === "proposal" && !x.closing && x.grant === g.handle.grant; }))
            return c.refuse(ws, a, "too_many", w.CLOSE.REFUSED);
        ws.serializeAttachment(reader);
        c.send(ws, JSON.stringify({ t: "proposal.ready", cursor: g.cursor, pages: g.cuts }));
        c.reschedule();
    }
    page(ws: S, a: ProposalReader, cursor: number): void {
        const c = this.core;
        const g = this.get(a.grant);
        if (!g || !this.valid(g)) {
            if (g)
                this.drop(g);
            return c.closeSocket(ws, a, w.CLOSE.REFUSED);
        }
        if (cursor >= g.cuts.length || cursor > g.cursor || cursor < g.cursor - 1 || g.responses >= 2 * g.cuts.length)
            return c.refuse(ws, a, "bad_request", w.CLOSE.REFUSED);
        const [first, end] = g.cuts[cursor]!, chain: string[] = [];
        for (let v = first + 1; v <= end; v++)
            chain.push(c.kv.get<string>(`roster:${v}`)!);
        const stored = c.kv.get<string>(dataKey(a.grant));
        if (stored === undefined)
            return c.closeSocket(ws, a, w.CLOSE.REFUSED);
        const proposal = cursor === g.cuts.length - 1 ? (JSON.parse(stored) as string[])[0]! : null;
        const data = { chain, proposal }, pageBytes = utf8Len(JSON.stringify(data));
        const frame = JSON.stringify({ t: "proposal.page", cursor, ...data });
        if (utf8Len(frame) > w.MAX_FRAME || g.sent + pageBytes > 2 * g.bytes)
            return c.refuse(ws, a, "too_large", w.CLOSE.REFUSED);
        g.cursor = Math.max(g.cursor, cursor + 1);
        g.responses++;
        g.sent += pageBytes;
        c.kv.put(key(a.grant), g);
        c.send(ws, frame);
    }
}
