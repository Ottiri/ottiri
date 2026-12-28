// The native adapter's Permission Prompts: the core's prompt and outcome convert to the
// app's types, and an answer passes its numbers to the core as it expects them.

type SnapListener = { onSnapshot(s: unknown): void };

const mockState: { answers: unknown[][]; stops?: unknown[][]; stop?: number; outcome: number; snap: SnapListener | null } = {
  answers: [],
  outcome: 1,
  snap: null,
};

jest.mock('ottiri-ffi', () => {
  const tags = (names: string[]) => Object.fromEntries(names.map((n) => [n, n]));
  const handle = {
    answerPrompt: async (...a: unknown[]) => {
      mockState.answers.push(a);
      return mockState.outcome;
    },
    stopAgent: async (...a: unknown[]) => {
      (mockState.stops ??= []).push(a);
      return mockState.stop;
    },
    dispose() {},
  };
  return {
    AgentState: { Working: 0, NeedsYou: 1, Finished: 2, Ended: 3 },
    AnswerOutcome: { Answered: 1, AlreadyAnswered: 2 },
    StopOutcome: { Asked: 0, NotWorking: 1, NotNow: 2 },
    KeyProtection: { StrongBox: 0, Tee: 1, SecureEnclave: 2, Software: 3 },
    RosterRole: { Desktop: 0, Daemon: 1, Mobile: 2 },
    Speaker: { User: 0, Agent: 1 },
    StepKind: { Read: 0, Search: 1, Run: 2, Edit: 3, Write: 4, Web: 5, WebSearch: 6, Agent: 7, Wait: 8, Plan: 9, Question: 10, Other: 11 },
    UpdateSide: { App: 0, Daemon: 1 },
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
    FfiError: { instanceOf: () => false },
    FfiError_Tags: {},
    RingHandle: {
      open(_dir: string, _pushDir: string, l: SnapListener) {
        mockState.snap = l;
        return handle;
      },
    },
    parseOffer: () => {
      throw new Error('unused');
    },
  };
});

jest.mock('../../modules/ottiri-vault/src', () => ({
  __esModule: true,
  default: { ensureInstalled: () => '/data' },
}));

import { answerOutcome, createNativeRingClient, permissionPrompt } from '../ring/native';
import type { Snapshot } from '../ring/types';

describe('native Permission Prompts', () => {
  it('a prompt converts: bigint id to a number, labels copied', () => {
    const options = ['Yes', 'No'];
    const p = permissionPrompt({ id: BigInt(2 ** 52 + 1), text: 'Proceed?', options });
    expect(p).toEqual({ id: 2 ** 52 + 1, text: 'Proceed?', options: ['Yes', 'No'] });
    expect(p.options).not.toBe(options);
  });

  it('the outcome converts', () => {
    expect(answerOutcome(1 as never)).toBe('answered');
    expect(answerOutcome(2 as never)).toBe('already-answered');
  });

  it('a Terminal in a snapshot carries its prompt', () => {
    const client = createNativeRingClient();
    let got: Snapshot | null = null;
    client.subscribe((s) => {
      got = s;
    });
    const t = {
      id: 't1',
      cwd: '/p',
      unread: false,
      createdAtMs: BigInt(0),
      skipPermissions: false,
      hasSession: true,
      prompt: { id: BigInt(9), text: 'Proceed?', options: ['Yes'] },
    };
    mockState.snap?.onSnapshot({
      link: { tag: 'Idle' },
      members: [],
      hosts: [
        {
          member: { signKey: 'a', name: 'a', role: 1, presence: { tag: 'Unknown' }, isMe: false },
          session: { tag: 'Ready' },
          terminals: [t, { ...t, id: 't2', prompt: undefined }],
          stale: false,
          sessionEpoch: BigInt(1),
          listRevision: BigInt(1),
        },
      ],
      rosterVersion: BigInt(1),
    });
    const s = got as unknown as Snapshot;
    expect(s.hosts[0].terminals[0].prompt).toEqual({ id: 9, text: 'Proceed?', options: ['Yes'] });
    expect(s.hosts[0].terminals[1].prompt).toBeUndefined();
    client.dispose();
  });

  it('a Stop passes the stamp it saw, and its outcome converts', async () => {
    const client = createNativeRingClient();
    client.subscribe(() => {});
    for (const [n, said] of [[0, 'asked'], [1, 'not-working'], [2, 'not-now']] as const) {
      mockState.stop = n;
      await expect(client.stopAgent('h', 't', 1234, 7)).resolves.toBe(said);
    }
    expect(mockState.stops?.[0]).toEqual(['h', 't', BigInt(1234), BigInt(7)]);
    client.dispose();
  });

  it('an answer passes bigints for the id and the session, the option as is', async () => {
    mockState.answers = [];
    const client = createNativeRingClient();
    client.subscribe(() => {});
    mockState.outcome = 1;
    await expect(client.answerPrompt('h', 't', 42, 2, 7)).resolves.toBe('answered');
    mockState.outcome = 2;
    await expect(client.answerPrompt('h', 't', 42, 0, 7)).resolves.toBe('already-answered');
    // Nonsense numbers name no prompt, option or session (the core sends nothing).
    await client.answerPrompt('h', 't', -1, -1, Number.NaN);
    expect(mockState.answers).toEqual([
      ['h', 't', BigInt(42), 2, BigInt(7)],
      ['h', 't', BigInt(42), 0, BigInt(7)],
      ['h', 't', BigInt(0), 0xffffffff, BigInt(0)],
    ]);
    client.dispose();
  });
});
