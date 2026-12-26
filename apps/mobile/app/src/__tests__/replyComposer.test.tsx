import { act, fireEvent, render } from '@testing-library/react-native';
import { FakeRingClient } from '../ring/fake';
import type { ReplyRefusal, RingFailure } from '../ring/types';
import { ReplyComposer } from '../ui/ReplyComposer';
import { clearReplies, sendDraft, setDraft } from '../ui/replyStore';

let mockLocked = false;
jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: mockLocked, isLocked: () => mockLocked }),
}));

describe('ReplyComposer under the App lock', () => {
  beforeEach(() => clearReplies());

  it('is disabled while locked and sends nothing; once unlocked it sends', () => {
    const onSend = jest.fn();
    setDraft('h', 't', 'secret plan');
    mockLocked = true;
    // A new element each time: the lock comes from the (mocked) context, not the props.
    const ui = () => (
      <ReplyComposer hostKey="h" terminalId="t" gate="ok" agent="Claude Code" hostName="Desk" onSend={onSend} />
    );
    const r = render(ui());
    expect(r.getByTestId('chat-compose').props.editable).toBe(false);
    expect(r.getByTestId('chat-send').props.accessibilityState).toEqual({ disabled: true });
    fireEvent.press(r.getByTestId('chat-send'));
    expect(onSend).not.toHaveBeenCalled();
    mockLocked = false;
    r.rerender(ui());
    expect(r.getByTestId('chat-compose').props.editable).toBe(true);
    fireEvent.press(r.getByTestId('chat-send'));
    expect(onSend).toHaveBeenCalledTimes(1);
  });

  it('drafts are per Terminal', () => {
    setDraft('h', 'a', 'for a');
    const r = render(
      <ReplyComposer hostKey="h" terminalId="b" gate="ok" agent="Codex" hostName="Desk" onSend={() => {}} />,
    );
    expect(r.getByTestId('chat-compose').props.value).toBe('');
  });

  it('offers no "Open terminal" for a failure, but for a waiting reply the agent was never ready for', async () => {
    const refused = (reason: ReplyRefusal, returned: boolean): RingFailure => ({ kind: 'reply-refused', reason, returned });
    const failures: RingFailure[] = [
      ...(['needs-you', 'queue-full', 'not-chat', 'ended', 'backlog-full', 'stuck', 'no-nonblock', 'unsupported', 'gone'] as const).map(
        (r) => refused(r, false),
      ),
      ...(['needs-you', 'ended', 'expired', 'cancelled', 'stopping', 'stuck', 'other'] as const).map((r) =>
        refused(r, true),
      ),
      { kind: 'indeterminate', reason: 'unknown' },
      { kind: 'host-offline' },
      { kind: 'invalid-reply', reason: 'control' },
    ];
    const outcomes: [RingFailure, boolean][] = [...failures.map((f): [RingFailure, boolean] => [f, false]), [refused('not-ready', true), true]];
    for (const [failure, offered] of outcomes) {
      clearReplies();
      const fake = new FakeRingClient();
      fake.sendReplyResult = { failure };
      setDraft('h', 't', 'hello');
      const r = render(
        <ReplyComposer hostKey="h" terminalId="t" gate="ok" agent="Codex" hostName="Desk" onSend={() => {}} onTerminal={() => {}} />,
      );
      await act(async () => {
        sendDraft({ client: fake, hostKey: 'h', terminalId: 't', sessionEpoch: 1 });
        await new Promise((res) => setTimeout(res, 0));
      });
      expect([failure, !!r.queryByTestId('chat-compose-to-terminal')]).toEqual([failure, offered]);
      r.unmount();
    }
  });
});
