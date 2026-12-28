// Agent access: what a change needs, what it says, and what a request may be given.
import fc from 'fast-check';
import { right, rights } from '../../test/arbitraries';
import { allFeatures, featuresWithout, host, snap, terminal } from '../../test/fixtures';
import type { AccessRequest, HostSession, RightsChange } from '../ring/types';
import { strings } from '../strings';
import {
  accessAvailability,
  accessMarks,
  BIOMETRIC_TITLE_MAX,
  changeError,
  changeShown,
  describeChange,
  grantOf,
  isEnabling,
  linkCandidates,
  outcomeLabel,
  requestView,
} from '../ui/access';

const a = strings.access;
const ready: HostSession = { kind: 'ready' };
const online = { kind: 'online' as const };

const change: fc.Arbitrary<RightsChange> = fc.oneof(
  fc.record({ op: fc.constant('link-add' as const), target: fc.constantFrom('t0', 't1'), answerPrompts: fc.boolean() }),
  fc.record({ op: fc.constant('link-set-answer' as const), target: fc.constantFrom('t0', 't1'), answerPrompts: fc.boolean() }),
  fc.record({ op: fc.constant('link-remove' as const), target: fc.constantFrom('t0', 't1') }),
  fc.record({ op: fc.constant('control' as const), on: fc.boolean() }),
  fc.record({ op: fc.constant('grant' as const), request: fc.constantFrom('q1', 'q2'), target: fc.constantFrom('t0', undefined), answerPrompts: fc.boolean() }),
  fc.record({ op: fc.constant('decline' as const), request: fc.constantFrom('q1', 'q2') }),
);

/** A name that starts with its own letter, so that it is found in a title. */
const name = (first: string) =>
  fc.tuple(fc.constantFrom('a', '😀', 'é', ' '), fc.integer({ min: 0, max: 200 })).map(([ch, n]) => first + ch.repeat(n));

const length = (s: string) => [...s].length;

describe('an enabling change', () => {
  // Bug: a long Terminal name pushed the rest of the prompt's title off the screen, so the
  // person confirmed a change without seeing for which agent or to which Terminal it was.
  it('names holder and target within the length of a prompt title', () => {
    fc.assert(
      fc.property(change, name('Ä'), name('Ö'), fc.boolean(), fc.boolean(), (c, holder, target, control, existing) => {
        const text = describeChange(c, { holder, target, control, existing });
        if (!text) return;
        expect(length(text.biometric)).toBeLessThanOrEqual(BIOMETRIC_TITLE_MAX);
        expect(text.biometric).toContain('Ä');
        if (c.op !== 'control' && !(c.op === 'grant' && control)) expect(text.biometric).toContain('Ö');
        // Short names stay whole.
        if (length(holder) + length(target) < 20) expect(text.biometric).toContain(holder);
        expect(text.biometric).not.toMatch(/[\ud800-\udbff](?![\udc00-\udfff])/);
        // The sheet names both as well, in its title or its body.
        if (c.op === 'link-add' || c.op === 'link-set-answer') {
          expect(`${text.title}${text.body}`).toContain('Ä');
          expect(`${text.title}${text.body}`).toContain('Ö');
        }
        expect(text.ok).not.toBe('');
      }),
    );
  });

  // Bug: a change without its own texts would have been sent with no confirmation.
  it('is exactly one that gives more, and always has its texts', () => {
    fc.assert(
      fc.property(change, (c) => {
        const gives = c.op === 'link-add' || c.op === 'grant' || (c.op === 'control' && c.on) || (c.op === 'link-set-answer' && c.answerPrompts);
        expect(isEnabling(c)).toBe(gives);
        expect(describeChange(c, { holder: 'H' }) !== null).toBe(gives);
      }),
    );
  });
});

describe('a request', () => {
  const req = fc.record({ id: fc.constantFrom('q1', 'q2'), right, reason: fc.constantFrom(undefined, 'to test'), atMs: fc.nat(5) });
  const terminals = fc.array(fc.record({ agent: fc.constantFrom('claude', undefined), exitCode: fc.constantFrom(undefined, 0) }), { minLength: 2, maxLength: 3 });

  // Bug: a request of a kind this phone does not know, and the removal of a device, were shown
  // as a Link or as Control that the person could give.
  // Bug: "answers prompts" was on in the grant although nobody had turned it on.
  it('is given as what it asks for, or cannot be given here', () => {
    fc.assert(
      fc.property(req, terminals, fc.constantFrom(undefined, 't1'), fc.boolean(), (q: AccessRequest, ts, picked, answer) => {
        const list = ts.map((t, i) => terminal(`t${i}`, t));
        const h = host('h', online, ready, list);
        const v = requestView(q, h, list[0], snap([h]), String);
        const grant = grantOf(v, picked, answer);
        expect(grant).toMatchObject({ op: 'grant', request: q.id });
        if (q.right.kind === 'other' || q.right.kind === 'ring-remove') {
          expect(v.givable).toBe(false);
          expect(v.kind.kind).toBe(q.right.kind);
          expect(grant).toEqual({ op: 'grant', request: q.id, answerPrompts: false });
          return;
        }
        expect(v.givable).toBe(true);
        if (q.right.kind === 'control') {
          expect(v.kind.kind).toBe('control');
          expect(grant).toEqual({ op: 'grant', request: q.id, answerPrompts: false });
          return;
        }
        expect(v.kind.kind).toMatch(/^link-/);
        expect(grant).toMatchObject({ answerPrompts: answer });
        // What it asks for is said, though it is not given by itself.
        expect(v.lines.includes(a.request.answerPrompts)).toBe(q.right.answerPrompts);
        // A target that is not there (or is the asking agent itself) has to be picked.
        const asked = list.find((t) => q.right.kind === 'link' && t.id === q.right.target?.terminal);
        const there = !!asked && asked.id !== 't0' && !!asked.agent && asked.exitCode === undefined;
        expect(v.needsTarget).toBe(!there);
        expect('target' in grant ? grant.target : undefined).toBe(picked ?? (there ? asked.id : undefined));
      }),
    );
  });

  // Bug: a removal whose outcome was not certain read as done.
  it('says what became of a removal only when it is known', () => {
    fc.assert(
      fc.property(fc.constantFrom(undefined, { state: 'removed' as const }, { state: 'uncertain' as const }, { state: 'failed' as const, code: 'member_changed' }, { state: 'failed' as const, code: 'x' }), (o) => {
        const label = outcomeLabel(o as Parameters<typeof outcomeLabel>[0]);
        expect(label === null).toBe(o === undefined);
        expect(label === a.request.outcome.removed).toBe(o?.state === 'removed');
        if (label !== null) expect(label).not.toContain('_');
      }),
    );
  });
});

const sessions = fc.constantFrom<HostSession>(ready, ready, ready, { kind: 'offline' }, { kind: 'opening' }, { kind: 'refused', reason: 'x' });
const features = fc.constantFrom(allFeatures, featuresWithout('rightsEdit'), featuresWithout('rights', 'rightsEdit'), undefined);
const agents = fc.array(fc.record({ agent: fc.constantFrom('claude', 'codex', undefined), exitCode: fc.constantFrom(undefined, undefined, 0), rights }), { minLength: 1, maxLength: 4 });

describe('rights can be changed', () => {
  // Bug: rights could be changed from a list of an earlier connection, and on an ended agent.
  it('only on a current list, for an agent that runs, where the computer takes it', () => {
    fc.assert(
      fc.property(sessions, features, fc.boolean(), agents, (session, f, stale, ts) => {
        const list = ts.map((t, i) => terminal(`t${i}`, t));
        const h = host('h', online, session, list, { features: f, stale });
        list.forEach((t) => {
          const may = session.kind === 'ready' && !stale && !!t.agent && t.exitCode === undefined && !!f?.rights && !!f.rightsEdit;
          expect(accessAvailability(h, t) === 'enabled').toBe(may);
          if (t.exitCode !== undefined) expect(accessMarks(t)).toBeNull();
        });
        expect(accessAvailability(h, terminal('gone'))).not.toBe('enabled');
      }),
    );
  });

  // Bug: the picker offered Terminals of other computers, which the computer then refused.
  it('to a running agent on the same computer, never to itself or twice', () => {
    fc.assert(
      fc.property(sessions, features, fc.boolean(), agents, agents, fc.constantFrom('add' as const, 'grant' as const), (session, f, stale, ts, others, mode) => {
        const list = ts.map((t, i) => terminal(`t${i}`, t));
        const h = host('h', online, session, list, { features: f, stale });
        const other = host('o', online, ready, others.map((t, i) => terminal(`t${i}`, t)));
        const rows = linkCandidates(h, list[0], snap([other, h]), mode).flatMap((g) => g.rows);
        const linked = new Set((list[0].rights?.links ?? []).map((l) => l.target.terminal));
        rows.forEach((r) => {
          expect(r.terminal.agent).toBeDefined();
          expect(r.terminal.exitCode).toBeUndefined();
          if (r.disabled) return;
          expect(r.hostKey).toBe('key-h');
          expect(r.terminal.id).not.toBe('t0');
          expect(session.kind === 'ready' && !stale && !!f?.rightsEdit).toBe(true);
          if (mode === 'add') expect(linked.has(r.terminal.id)).toBe(false);
        });
        // Every one that can be picked is offered.
        list.slice(1).forEach((t) => {
          if (accessAvailability(h, t) === 'enabled' && !(mode === 'add' && linked.has(t.id))) {
            expect(rows.some((r) => r.hostKey === 'key-h' && r.terminal.id === t.id && !r.disabled)).toBe(true);
          }
        });
      }),
    );
  });

  // Bug: the switch jumped back while the list still showed the old rights, or stayed "saving".
  it('and count as changed exactly when the list shows it', () => {
    fc.assert(
      fc.property(change, fc.option(rights, { nil: undefined, freq: 3 }), (c, shown) => {
        const h = host('h', online, ready);
        const r = shown ?? { links: [], requests: [], control: false };
        const to = 'target' in c ? r.links.filter((l) => l.target.terminal === c.target) : [];
        const pending = 'request' in c && r.requests.some((q) => q.id === c.request);
        const want = {
          'link-add': () => to.length > 0,
          'link-remove': () => to.length === 0,
          'link-set-answer': () => to.length > 0 && 'answerPrompts' in c && to[0].answerPrompts === c.answerPrompts,
          control: () => 'on' in c && r.control === c.on,
          grant: () => !pending,
          decline: () => !pending,
        }[c.op]();
        expect(changeShown(c, shown, h)).toBe(want);
      }),
      { numRuns: 1000 },
    );
  });

  // Bug: a code such as `save_failed` was on the screen as the reason.
  it('and a refusal reads as a sentence, except when it may have happened', () => {
    const codes = ['already_held', 'limit_reached', 'not_agent', 'self_target', 'unknown_terminal', 'not_found', 'remote_unsupported', 'exited', 'person_only', 'save_failed', 'shutting_down'];
    fc.assert(
      fc.property(fc.constantFrom(...codes), (code) => {
        const text = changeError({ kind: 'rights', code, message: `raw ${code}` });
        expect(text).toBeTruthy();
        expect(text).not.toContain(`raw ${code}`);
        expect(changeError({ kind: 'indeterminate', reason: code })).toBeNull();
      }),
    );
  });
});
