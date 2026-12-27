// The native adapter's usage reads: the app's names become the core's UsageRead, and the
// answer (JSON text) passes through. The generated bindings are replaced by a stub.

const mockCalls: unknown[][] = [];

jest.mock('ottiri-ffi', () => {
  const handle = {
    readUsage: async (host: string, read: number, opts?: unknown) => {
      mockCalls.push([host, read, opts]);
      return '{"present":false}';
    },
    dispose() {},
  };
  return {
    AgentState: { Working: 0, NeedsYou: 1, Finished: 2, Ended: 3 },
    KeyProtection: { StrongBox: 0, Tee: 1, SecureEnclave: 2, Software: 3 },
    RosterRole: { Desktop: 0, Daemon: 1, Mobile: 2 },
    Speaker: { User: 0, Agent: 1 },
    StepKind: { Read: 0, Search: 1, Run: 2, Edit: 3, Write: 4, Web: 5, WebSearch: 6, Agent: 7, Wait: 8, Plan: 9, Question: 10, Other: 11 },
    UpdateSide: { App: 0, Daemon: 1 },
    UsageRead: { StatuslineSetup: 0, ClaudeRateLimits: 1, CodexUsage: 2 },
    FfiError: { instanceOf: () => false },
    FfiError_Tags: {},
    RingHandle: { open: () => handle },
    parseOffer: () => {
      throw new Error('unused');
    },
  };
});

jest.mock('../../modules/ottiri-vault/src', () => ({
  __esModule: true,
  default: { ensureInstalled: () => '/data' },
}));

import { createNativeRingClient } from '../ring/native';

it('maps each read and passes the answer through', async () => {
  const client = createNativeRingClient();
  const signal = new AbortController().signal;
  await expect(client.readUsage('k', 'statusline')).resolves.toBe('{"present":false}');
  await client.readUsage('k', 'claude');
  await client.readUsage('k', 'codex', signal);
  expect(mockCalls).toEqual([
    ['k', 0, undefined],
    ['k', 1, undefined],
    ['k', 2, { signal }],
  ]);
});
