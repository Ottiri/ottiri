// Agent access through the native adapter, with the real generated records
// and errors (only the native calls are stubbed): rights, senders, the agent-send event and
// the Rights error convert; the six changes and the basis reach the core as built; the lock
// refuses a change and lets a withdrawal through.

const mockHandle: Record<string, jest.Mock> = {};

jest.mock('../../modules/ottiri-ffi/src/generated/ottiri_ffi-ffi', () => ({
  __esModule: true,
  default: new Proxy({}, { get: () => () => { throw new Error('native'); } }),
}));
jest.mock('ottiri-ffi', () => {
  const g = jest.requireActual('../../modules/ottiri-ffi/src/generated/ottiri_ffi');
  return { ...g, RingHandle: { open: () => mockHandle } };
});
jest.mock('../../modules/ottiri-vault/src', () => ({ __esModule: true, default: { ensureInstalled: () => '/data' } }));
jest.mock('../../modules/ottiri-push/src', () => ({ __esModule: true, default: null }));

import {
  ChatEvent,
  ChatItemView,
  ChatSenderView,
  FfiError,
  GrantorView,
  HostSession,
  Link,
  RequestStateView,
  RequestedRightView,
  OutcomeStateView,
  PresenceView,
  PushHostState,
  RightsChangeView,
  RosterRole,
} from '../../modules/ottiri-ffi/src/generated/ottiri_ffi';
import { chatEvent, chatSender, createNativeRingClient, failure, rights, rightsChange, snapshot } from '../ring/native';
import { RingError, type RightsChange } from '../ring/types';
import { lockGuardedClient } from '../security/lockedClient';

const emptyRights = { links: [], inbound: [], control: false, requests: [], answered: [] };

beforeEach(() => {
  for (const k of Object.keys(mockHandle)) delete mockHandle[k];
  Object.assign(mockHandle, {
    dispose: jest.fn(),
    changeRights: jest.fn(async () => emptyRights),
    beginRightsChange: jest.fn(() => BigInt(9)),
    cancelRightsChange: jest.fn(() => true),
    setPushTriggers: jest.fn(async () => undefined),
  });
});

it('rights convert', () => {
  const r = rights({
    links: [{ target: { terminal: 'B' }, answerPrompts: true, by: new GrantorView.Mobile(), atMs: 5n }],
    inbound: [{ holder: { host: 'k2', terminal: 'C' }, answerPrompts: false, by: new GrantorView.Terminal({ terminal: { terminal: 'D' } }), atMs: 6n }],
    control: true,
    requests: [
      { id: 'q1', right: new RequestedRightView.Link({ target: undefined, targetHint: 'the api', answerPrompts: false }), reason: 'r', atMs: 7n },
      { id: 'q2', right: new RequestedRightView.Control(), reason: undefined, atMs: 8n },
      { id: 'q3', right: new RequestedRightView.Other({ kind: 'time-travel' }), reason: undefined, atMs: 9n },
      { id: 'q4', right: new RequestedRightView.RingRemove({ device: 'old-laptop', expiresAtMs: 99n }), reason: 'sold it', atMs: 10n },
    ],
    answered: [
      { id: 'q0', right: new RequestedRightView.Control(), state: RequestStateView.Declined, atMs: 1n, answeredAtMs: 2n, outcome: undefined },
      {
        id: 'q5',
        right: new RequestedRightView.RingRemove({ device: 'tablet', expiresAtMs: 9n }),
        state: RequestStateView.Given,
        atMs: 1n,
        answeredAtMs: 2n,
        outcome: { state: OutcomeStateView.Failed, code: 'member_changed' },
      },
    ],
  });
  expect(r).toEqual({
    links: [{ target: { terminal: 'B' }, answerPrompts: true, by: { kind: 'mobile' }, atMs: 5 }],
    inbound: [{ holder: { host: 'k2', terminal: 'C' }, answerPrompts: false, by: { kind: 'terminal', terminal: { terminal: 'D' } }, atMs: 6 }],
    control: true,
    requests: [
      { id: 'q1', right: { kind: 'link', targetHint: 'the api', answerPrompts: false }, reason: 'r', atMs: 7 },
      { id: 'q2', right: { kind: 'control' }, atMs: 8 },
      // Another kind stays read-only: never read as Control.
      { id: 'q3', right: { kind: 'other', what: 'time-travel' }, atMs: 9 },
      { id: 'q4', right: { kind: 'ring-remove', device: 'old-laptop', expiresAtMs: 99 }, reason: 'sold it', atMs: 10 },
    ],
    answered: [
      { id: 'q0', right: { kind: 'control' }, state: 'declined', atMs: 1, answeredAtMs: 2 },
      {
        id: 'q5',
        right: { kind: 'ring-remove', device: 'tablet', expiresAtMs: 9 },
        state: 'given',
        atMs: 1,
        answeredAtMs: 2,
        outcome: { state: 'failed', code: 'member_changed' },
      },
    ],
  });
});

it('senders and the agent-send event convert', () => {
  expect(chatSender(new ChatSenderView.Terminal({ terminal: { terminal: 'B' }, name: 'Bee', agent: 'claude', hostName: 'laptop' }))).toEqual({
    kind: 'terminal', terminal: { terminal: 'B' }, name: 'Bee', agent: 'claude', hostName: 'laptop',
  });
  expect(chatSender(new ChatSenderView.User({ hostName: 'laptop' }))).toEqual({ kind: 'user', hostName: 'laptop' });
  expect(chatSender(new ChatSenderView.OtherAgent())).toEqual({ kind: 'other-agent' });
  expect(chatEvent(new ChatEvent.AgentSend({ reply: 'r1', from: new ChatSenderView.OtherAgent(), leftInInput: true }))).toEqual({
    kind: 'agent-send', reply: 'r1', from: { kind: 'other-agent' }, leftInInput: true,
  });
});

// A message another agent sent never reads as the user's own, however it comes in.
it('a message keeps who sent it', () => {
  const said = (id: string, from?: InstanceType<typeof ChatSenderView.OtherAgent>) =>
    ({ id, atMs: undefined, item: new ChatItemView.User({ text: 'yes', truncated: false, from, uncertain: false }) });
  const entries = [said('mine'), said('agent', new ChatSenderView.OtherAgent())];
  const events = [
    new ChatEvent.Reset({ session: 's', entries, hasOlder: false }),
    new ChatEvent.Append({ entries }),
    new ChatEvent.Older({ entries, hasOlder: false }),
  ];
  for (const e of events) {
    const got = chatEvent(e) as { entries: { id: string; item: { from?: unknown } }[] };
    expect(got.entries.map((x) => [x.id, x.item.from])).toEqual([['mine', undefined], ['agent', { kind: 'other-agent' }]]);
  }
});

// A right can be taken away also after other news of the computer: the change names the
// revision of the rights, not of the list.
it('a change is confirmed against the revision of the rights that were shown', () => {
  const host = (listRevision: bigint, rightsRevision: bigint) => ({
    member: { signKey: 'hk', name: 'work', role: RosterRole.Daemon, enrollmentId: 'e1', presence: new PresenceView.Unknown(), isMe: false },
    session: new HostSession.Ready(), terminals: [], stale: false, sessionEpoch: 3n, listRevision, rightsRevision, push: new PushHostState.Off(),
  });
  const s = snapshot({
    link: new Link.Connected({ limited: false }), members: [], hosts: [host(9n, 4n), host(2n, 7n)], rosterVersion: 1n, relayHosted: false, machines: [],
  } as never);
  expect(s.hosts.map((h) => [h.sessionEpoch, h.listRevision, h.rightsRevision])).toEqual([[3, 9, 4], [3, 2, 7]]);
});

it('the Rights error keeps its code and message', () => {
  expect(failure(new FfiError.Rights({ code: 'limit_reached', message: 'too many links' }))).toEqual({
    kind: 'rights', code: 'limit_reached', message: 'too many links',
  });
});

it('the six changes and the basis reach the core as built', async () => {
  const changes: RightsChange[] = [
    { op: 'link-add', target: 'B', answerPrompts: true },
    { op: 'link-set-answer', target: 'B', answerPrompts: false },
    { op: 'link-remove', target: 'B' },
    { op: 'control', on: true },
    { op: 'grant', request: 'q', target: 'C', answerPrompts: false },
    { op: 'decline', request: 'q' },
  ];
  const tags = changes.map((c) => rightsChange(c).tag);
  expect(tags).toEqual(['LinkAdd', 'LinkSetAnswer', 'LinkRemove', 'Control', 'Grant', 'Decline']);
  expect(rightsChange({ op: 'grant', request: 'q', answerPrompts: true })).toEqual(
    new RightsChangeView.Grant({ request: 'q', target: undefined, answerPrompts: true }),
  );
  const c = createNativeRingClient();
  // The token is minted for the exact change.
  expect(c.beginRightsChange('hk', 'A', changes[3])).toBe(9);
  expect(mockHandle.beginRightsChange).toHaveBeenCalledWith('hk', 'A', new RightsChangeView.Control({ on: true }));
  await expect(c.changeRights('hk', 'A', changes[3], { sessionEpoch: 2, rightsRevision: 11 }, 9)).resolves.toEqual(emptyRights);
  expect(mockHandle.changeRights).toHaveBeenCalledWith(
    'hk', 'A', new RightsChangeView.Control({ on: true }), { sessionEpoch: BigInt(2), rightsRevision: BigInt(11) }, BigInt(9),
  );
  mockHandle.changeRights.mockRejectedValueOnce(new FfiError.Stale({ reason: 'used' }));
  await expect(c.changeRights('hk', 'A', changes[3], { sessionEpoch: 2, rightsRevision: 11 }, 9)).rejects.toEqual(
    new RingError({ kind: 'stale', reason: 'used' }),
  );
  expect(c.cancelRightsChange(9)).toBe(true);
  expect(mockHandle.cancelRightsChange).toHaveBeenCalledWith(BigInt(9));
  await c.setPushTriggers({ needsYou: false, finished: true, asksAccess: false });
  expect(mockHandle.setPushTriggers).toHaveBeenCalledWith(false, true, false);
});

it('locked: a change reaches no native call; a withdrawal does', async () => {
  const c = lockGuardedClient(createNativeRingClient(), () => true);
  await expect(c.changeRights('hk', 'A', { op: 'control', on: false }, { sessionEpoch: 1, rightsRevision: 1 }, 1)).rejects.toEqual(
    new RingError({ kind: 'stale', reason: 'locked' }),
  );
  expect(mockHandle.changeRights).not.toHaveBeenCalled();
  expect(c.cancelRightsChange(1)).toBe(true);
  expect(c.beginRightsChange('hk', 'A', { op: 'control', on: false })).toBe(9);
});
