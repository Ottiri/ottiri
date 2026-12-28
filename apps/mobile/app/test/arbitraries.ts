// Random Terminals and Hosts for the property tests.
import fc from 'fast-check';
import type { AccessRequest, Host, HostSession, Link, Presence, RequestedRight, Rights, Snapshot, Terminal } from '../src/ring/types';
import { allFeatures, host, snap, terminal } from './fixtures';

const maybe = <T>(a: fc.Arbitrary<T>) => fc.option(a, { nil: undefined });
/** Few times, so that ties are common. */
export const time = fc.nat(5);

export const right: fc.Arbitrary<RequestedRight> = fc.oneof(
  fc.constant<RequestedRight>({ kind: 'control' }),
  fc.record({ kind: fc.constant('link' as const), target: maybe(fc.record({ terminal: fc.constantFrom('t0', 't1', 'gone') })), targetHint: maybe(fc.constant('the reviewer')), answerPrompts: fc.boolean() }),
  fc.record({ kind: fc.constant('ring-remove' as const), device: fc.constant('laptop'), expiresAtMs: time }),
  fc.record({ kind: fc.constant('other' as const), what: fc.constantFrom('control', 'link', 'new-kind') }),
);

export const request: fc.Arbitrary<AccessRequest> = fc.record({
  id: fc.constantFrom('q1', 'q2', 'q3'),
  right,
  reason: maybe(fc.constantFrom('', '  ', 'to run the tests')),
  atMs: time,
});

export const rights: fc.Arbitrary<Rights> = fc.record({
  links: fc.array(fc.record({ target: fc.record({ terminal: fc.constantFrom('t0', 't1', 't2') }), answerPrompts: fc.boolean(), by: fc.constant({ kind: 'mobile' as const }), atMs: time }), { maxLength: 2 }),
  inbound: fc.constant([]),
  control: fc.boolean(),
  requests: fc.array(request, { maxLength: 3 }),
  answered: fc.constant([]),
});

export const terminalOver: fc.Arbitrary<Partial<Terminal>> = fc.record({
  agent: fc.constantFrom('claude', 'codex', 'pi', undefined),
  agentStatus: fc.constantFrom('working' as const, 'needs-you' as const, 'finished' as const, 'ended' as const, undefined),
  statusAtMs: maybe(time),
  createdAtMs: time,
  unread: fc.boolean(),
  exitCode: fc.constantFrom(undefined, undefined, undefined, 0, 1),
  rights: maybe(rights),
  prompt: maybe(fc.record({ id: fc.nat(3), text: fc.constantFrom('', 'Run npm test?\nDo you want to proceed?'), options: fc.constant(['Yes', 'No']) })),
  lastLine: maybe(fc.record({ from: fc.constantFrom('user' as const, 'agent' as const), text: fc.constantFrom('the last line', 'more words') })),
  background: maybe(fc.record({ works: fc.boolean(), label: fc.constant('cargo build'), more: fc.nat(2) })),
  inputHeld: maybe(fc.boolean()),
  ownScreen: maybe(fc.boolean()),
});

export const presence: fc.Arbitrary<Presence> = fc.constantFrom<Presence>({ kind: 'online' }, { kind: 'never-connected' }, { kind: 'closed', reason: 'quit' }, { kind: 'unreachable' }, { kind: 'unknown' });

export const session: fc.Arbitrary<HostSession> = fc.constantFrom<HostSession>(
  { kind: 'offline' },
  { kind: 'opening' },
  { kind: 'ready' },
  { kind: 'needs-update', update: 'app', ours: { min: 1, max: 1 }, theirs: { min: 2, max: 2 }, daemonVersion: '9' },
  { kind: 'needs-update', update: 'daemon', ours: { min: 2, max: 2 }, theirs: { min: 1, max: 1 }, daemonVersion: '1' },
  { kind: 'refused', reason: 'x' },
  { kind: 'failed', reason: 'x' },
);

export const link: fc.Arbitrary<Link> = fc.constantFrom<Link>({ kind: 'connected', limited: false }, { kind: 'connected', limited: true }, { kind: 'connecting', attempt: 1 }, { kind: 'waiting', retryInMs: 5, error: '' }, { kind: 'idle' }, { kind: 'stopped' });

export const connected: Link = { kind: 'connected', limited: false };

/** Hosts h0, h1, … with Terminals t0, t1, … */
export const hosts = (max = 3): fc.Arbitrary<Host[]> =>
  fc
    .array(fc.record({ presence, session, stale: fc.boolean(), terminals: fc.array(terminalOver, { maxLength: 4 }), features: fc.constantFrom(allFeatures, undefined, { ...allFeatures, rights: false, rightsEdit: false }, { ...allFeatures, rightsEdit: false }) }), { maxLength: max })
    .map((all) => all.map((h, i) => host(`h${i}`, h.presence, h.session, h.terminals.map((t, k) => terminal(`t${k}`, t)), { stale: h.stale, features: h.features })));

export const snapshot: fc.Arbitrary<Snapshot> = fc.tuple(hosts(), link, fc.nat(2)).map(([h, l, rosterVersion]) => snap(h, { link: l, rosterVersion }));
