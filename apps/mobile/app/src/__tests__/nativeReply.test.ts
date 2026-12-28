// The native adapter's Chat View replies: sendReply passes the session to the core as a
// bigint, and the core's refusals convert to the app's failures.

type SnapListener = { onSnapshot(s: unknown): void };
type MockProgressListener = { onProgress(p: number): void };

const mockState: {
  replies: unknown[][];
  cancels: unknown[][];
  reads: unknown[][];
  acknowledgements: unknown[][];
  renames: unknown[][];
  error: unknown;
  cancelled: boolean;
  refreshed: (() => void) | null;
} = { replies: [], cancels: [], reads: [], acknowledgements: [], renames: [], error: null, cancelled: true, refreshed: null };

jest.mock('ottiri-ffi', () => {
  const tags = (names: string[]) => Object.fromEntries(names.map((n) => [n, n]));
  const handle = {
    connect: async () => {},
    refresh: () => new Promise<void>((done) => { mockState.refreshed = done; }),
    sendReply: async (...a: unknown[]) => {
      mockState.replies.push(a);
      if (mockState.error) {
        throw mockState.error;
      }
      // The core reports where the reply is through its listener (ReplyProgress: 0 queued, 1 typing).
      const mockListener = a[7] as MockProgressListener;
      mockListener.onProgress(0);
      mockListener.onProgress(1);
    },
    cancelReply: async (...a: unknown[]) => {
      mockState.cancels.push(a);
      if (mockState.error) {
        throw mockState.error;
      }
      return mockState.cancelled;
    },
    markRead: (...a: unknown[]) => mockState.reads.push(a),
    renameTerminal: async (...a: unknown[]) => {
      mockState.renames.push(a);
      if (mockState.error) {
        throw mockState.error;
      }
    },
    acknowledgeInput: async (...a: unknown[]) => { mockState.acknowledgements.push(a); },
    dispose() {},
  };
  return {
    AgentState: { Working: 0, NeedsYou: 1, Finished: 2, Ended: 3 },
    AnswerOutcome: { Answered: 1, AlreadyAnswered: 2 },
    KeyProtection: { StrongBox: 0, Tee: 1, SecureEnclave: 2, Software: 3 },
    RosterRole: { Desktop: 0, Daemon: 1, Mobile: 2 },
    Speaker: { User: 0, Agent: 1 },
    StepKind: { Read: 0, Search: 1, Run: 2, Edit: 3, Write: 4, Web: 5, WebSearch: 6, Agent: 7, Wait: 8, Plan: 9, Question: 10, Other: 11 },
    UpdateSide: { App: 0, Daemon: 1 },
    ReplyProgress: { Queued: 0, Typing: 1 },
    ChatEvent_Tags: tags(['Reset', 'Append', 'Older', 'OlderFailed', 'State']),
    ChatItemView_Tags: tags(['User', 'Agent', 'ToolCall', 'ToolResult', 'CommandFailed', 'Compacted']),
    ChatState_Tags: tags(['Connecting', 'Live', 'Unsupported', 'Unavailable', 'Gone']),
    LiveEvent_Tags: tags(['State', 'Size', 'Output', 'Exit']),
    LiveState_Tags: tags(['Waiting', 'Live', 'Unsupported', 'Refused', 'Gone']),
    DeviceStatus_Tags: tags(['Unpaired', 'Paired', 'KeysUnavailable']),
    HostSession_Tags: tags(['Offline', 'Opening', 'Ready', 'NeedsUpdate', 'Refused', 'Failed']),
    Link_Tags: tags(['Idle', 'Connecting', 'Connected', 'Waiting', 'Removed', 'Stopped']),
    PresenceView_Tags: tags(['Online', 'NeverConnected', 'Closed', 'Unreachable', 'Unknown']),
    PushHostState_Tags: tags(['Unsupported', 'Off', 'Pending', 'Registered', 'Failed']),
    FfiError: { instanceOf: (e: unknown) => typeof e === 'object' && e !== null && 'tag' in e },
    FfiError_Tags: tags(['ReplyRefused', 'InvalidReply', 'InvalidName', 'Indeterminate', 'HostOffline', 'Daemon']),
    RingHandle: {
      open(_dir: string, _pushDir: string, _l: SnapListener) {
        return handle;
      },
    },
    parseOffer: () => {
      throw new Error('unused');
    },
    newReplyId: () => '6f0c1d2e-0000-4000-8000-0000000000a1',
  };
});

jest.mock('../../modules/ottiri-vault/src', () => ({
  __esModule: true,
  default: { ensureInstalled: () => '/data' },
}));

import { createNativeRingClient, daemonFailure, failure, nameCheck } from '../ring/native';
import { RingError } from '../ring/types';

describe('native Chat View replies', () => {
  it('sends with the session as a bigint, the reply id and a progress listener', async () => {
    const c = createNativeRingClient();
    c.subscribe(() => {});
    const progress: string[] = [];
    await c.sendReply('hk', 't1', 'fix it', 7, undefined, undefined, 'r1', (p) => progress.push(p));
    await c.sendReply('hk', 't1', 'x', Number.NaN, undefined, undefined, 'r2');
    // A photo goes as its base64, before the session.
    await c.sendReply('hk', 't1', '', 2, { b64: '/9j/AA==' }, 'observed-f', 'r3');
    expect(mockState.replies.map((a) => a.slice(0, 7))).toEqual([
      ['hk', 't1', 'fix it', undefined, BigInt(7), undefined, 'r1'],
      ['hk', 't1', 'x', undefined, BigInt(0), undefined, 'r2'],
      ['hk', 't1', '', '/9j/AA==', BigInt(2), 'observed-f', 'r3'],
    ]);
    // The core's progress, as the app's.
    expect(progress).toEqual(['queued', 'typing']);
  });

  it('makes reply ids in the core and wires cancelReply', async () => {
    const c = createNativeRingClient();
    c.subscribe(() => {});
    expect(c.newReplyId()).toBe('6f0c1d2e-0000-4000-8000-0000000000a1');
    await expect(c.cancelReply('hk', 't1', 'r1')).resolves.toBe(true);
    mockState.cancelled = false;
    await expect(c.cancelReply('hk', 't1', 'r2')).resolves.toBe(false);
    expect(mockState.cancels).toEqual([
      ['hk', 't1', 'r1'],
      ['hk', 't1', 'r2'],
    ]);
    mockState.error = { tag: 'HostOffline', inner: {} };
    await expect(c.cancelReply('hk', 't1', 'r3')).rejects.toEqual(new RingError({ kind: 'host-offline' }));
    mockState.error = null;
    mockState.cancelled = true;
  });

  it('a refresh ends when the core has looked at every connection, not before', async () => {
    const c = createNativeRingClient();
    c.subscribe(() => {});
    let ended = false;
    const refresh = c.refresh().then(() => { ended = true; });
    for (let n = 0; n < 20; n++) await Promise.resolve();
    expect(mockState.refreshed).not.toBeNull();
    expect(ended).toBe(false);
    mockState.refreshed!();
    await refresh;
    expect(ended).toBe(true);
  });

  it('passes observed local reads and standalone identity without draft payload', async () => {
    const c = createNativeRingClient(); c.subscribe(() => {});
    c.markRead('h', 't', 42, 'observed-f');
    await c.acknowledgeInput('h', 't', 'observed-f', 7);
    expect(mockState.reads).toEqual([['h', 't', 42n, 'observed-f']]);
    expect(mockState.acknowledgements).toEqual([['h', 't', 'observed-f', 7n]]);
  });

  it('refusals convert; an unknown reason from a newer core is internal', async () => {
    const e = (tag: string, inner: object) => ({ tag, inner });
    for (const reason of ['needs-you', 'queue-full', 'not-chat', 'ended', 'backlog-full', 'stuck', 'no-nonblock', 'unsupported', 'gone']) {
      expect(failure(e('ReplyRefused', { reason, returned: false }))).toEqual({ kind: 'reply-refused', reason, returned: false });
    }
    // The computer holds such a reply, so it is no refusal at send time.
    expect(failure(e('ReplyRefused', { reason: 'not-ready', returned: false })).kind).toBe('internal');
    // Came back after it waited.
    for (const reason of ['needs-you', 'ended', 'expired', 'not-ready', 'cancelled', 'stopping', 'stuck', 'other']) {
      expect(failure(e('ReplyRefused', { reason, returned: true }))).toEqual({ kind: 'reply-refused', reason, returned: true });
    }
    expect(failure(e('ReplyRefused', { reason: 'future', returned: true }))).toEqual({
      kind: 'reply-refused',
      reason: 'other',
      returned: true,
    });
    for (const reason of ['blank', 'too-long', 'control', 'photo', 'photo-too-large']) {
      expect(failure(e('InvalidReply', { reason }))).toEqual({ kind: 'invalid-reply', reason });
    }
    expect(failure(e('ReplyRefused', { reason: 'future', returned: false })).kind).toBe('internal');
    expect(failure(e('Indeterminate', { reason: 'unconfirmed' }))).toEqual({ kind: 'indeterminate', reason: 'unconfirmed' });
    expect(failure(e('Indeterminate', { reason: 'unknown' }))).toEqual({ kind: 'indeterminate', reason: 'unknown' });
    const c = createNativeRingClient();
    c.subscribe(() => {});
    mockState.error = e('ReplyRefused', { reason: 'needs-you', returned: true });
    await expect(c.sendReply('hk', 't1', 'x', 1, undefined, undefined, 'r9')).rejects.toEqual(
      new RingError({ kind: 'reply-refused', reason: 'needs-you', returned: true }),
    );
    mockState.error = null;
  });
});

describe('native resume refusals', () => {
  it('a session open elsewhere or still closing is classified; other messages are not', () => {
    const e = (message: string) => failure({ tag: 'Daemon', inner: { message } });
    expect(e('session is open in another terminal')).toEqual({
      kind: 'daemon',
      message: 'session is open in another terminal',
      forbidden: false,
      indeterminate: false,
      session: 'open',
    });
    // The Daemon names the Terminal to a client that may see it.
    expect(e('session is open in another terminal: 6f0c1d2e-0000-4000-8000-000000000000')).toMatchObject({ session: 'open' });
    expect(e('session is still closing; try again')).toMatchObject({ session: 'closing', indeterminate: false });
    for (const m of ['forbidden for mobile: x', 'open-indeterminate: x', 'terminal t1 already exists', 'boom']) {
      expect(daemonFailure(m)).not.toHaveProperty('session');
    }
  });

  it('a message starting with an error code keeps the code apart from the message', () => {
    expect(daemonFailure('limit_reached: this Host still owes build-box (abcd1234) the cleanup')).toEqual({
      kind: 'daemon',
      code: 'limit_reached',
      message: 'this Host still owes build-box (abcd1234) the cleanup',
      forbidden: false,
      indeterminate: false,
    });
    expect(daemonFailure('save_failed: a: b')).toMatchObject({ code: 'save_failed', message: 'a: b' });
    // No code: as it was, and the prefixes the app reads are not codes.
    for (const m of ['ottiri-host is upgrading or shutting down', 'forbidden for mobile: x', 'open-indeterminate: x']) {
      expect(daemonFailure(m)).not.toHaveProperty('code');
      expect(daemonFailure(m)).toMatchObject({ message: m });
    }
    expect(daemonFailure('forbidden for mobile: x')).toMatchObject({ forbidden: true });
    expect(daemonFailure('open-indeterminate: x')).toMatchObject({ indeterminate: true });
  });
});

describe('native rename', () => {
  const e = (tag: string, inner: object) => ({ tag, inner });

  it('passes the name (undefined: the automatic name) and the session as a bigint', async () => {
    mockState.renames = [];
    const c = createNativeRingClient();
    c.subscribe(() => {});
    await c.renameTerminal('hk', 't1', 'Fix login', 3);
    await c.renameTerminal('hk', 't1', null, 3);
    expect(mockState.renames).toEqual([
      ['hk', 't1', 'Fix login', 3n],
      ['hk', 't1', undefined, 3n],
    ]);
  });

  it('the core refusals convert, not-durable stays indeterminate', async () => {
    expect(failure(e('InvalidName', { reason: 'blank', maxChars: 256 }))).toEqual({ kind: 'invalid-name', reason: 'blank', maxChars: 256 });
    expect(failure(e('Indeterminate', { reason: 'not-durable' }))).toEqual({ kind: 'indeterminate', reason: 'not-durable' });
    const c = createNativeRingClient();
    c.subscribe(() => {});
    mockState.error = e('InvalidName', { reason: 'controls', maxChars: 256 });
    await expect(c.renameTerminal('hk', 't1', 'a', 1)).rejects.toEqual(
      new RingError({ kind: 'invalid-name', reason: 'controls', maxChars: 256 }),
    );
    mockState.error = null;
  });

  it('the name check is the core\'s; an unexpected error is not a valid name', () => {
    expect(nameCheck(() => 'Fix login')).toEqual({ ok: true, name: 'Fix login' });
    expect(nameCheck(() => { throw e('InvalidName', { reason: 'too-long', maxChars: 256 }); })).toEqual({ ok: false, reason: 'too-long', maxChars: 256 });
    expect(nameCheck(() => { throw new Error('boom'); })).toEqual({ ok: false, reason: 'internal', maxChars: 0 });
  });
});
