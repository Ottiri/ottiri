// The prompt card: its buttons, the answer's states, a new prompt starting over, and
// the text-only and waiting notes.
import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { Dimensions, ScrollView } from 'react-native';
import { appearanceNative } from '../../test/mocks/appearance';
import { palettes } from '../theme/palette';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, PermissionPrompt, Terminal } from '../ring/types';
import { CARD_MAX_SHARE, PromptCard, SENT_RETAIN_MS } from '../ui/PromptCard';
import { strings } from '../strings';
import { host, snap, terminal } from '../../test/fixtures';

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const prompt: PermissionPrompt = {
  id: 42,
  text: 'Bash command\n\n  ls -la /tmp\n\nDo you want to proceed?',
  options: ['Yes', "Yes, and don't ask again", 'No'],
};

function setup(p: PermissionPrompt | null = prompt, over: Partial<Host> = {}, onTerminal?: () => void) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  const t = terminal('t1', { agentStatus: 'needs-you', prompt: p ?? undefined });
  const h = host('h', online, ready, [t], { sessionEpoch: 3, ...over });
  fake.emit(snap([h]));
  const ui = (tt: Terminal, hh: Host) => (
    <RingProvider client={fake}>
      <PromptCard hostKey="key-h" host={hh} terminal={tt} onTerminal={onTerminal} />
    </RingProvider>
  );
  const r = render(ui(t, h));
  return { fake, rerender: (tt: Terminal, hh: Host = h) => r.rerender(ui(tt, hh)), h };
}

const flush = () => act(async () => {});

describe('PromptCard', () => {
  it('shows the text and one labelled button per option', () => {
    setup();
    expect(screen.getByTestId('prompt-text').props.children).toBe(prompt.text);
    for (const [i, label] of prompt.options.entries()) {
      const b = screen.getByTestId(`prompt-option-${i}`);
      expect(b.props.accessibilityLabel).toBe(strings.prompt.a11y.option(label, i + 1, 3));
    }
    expect(screen.getByText(strings.prompt.heading)).toBeTruthy();
    expect(screen.getByLabelText(strings.prompt.a11y.card(prompt.text))).toBeTruthy();
  });

  it('a tap answers that option on the Host session shown', async () => {
    const { fake } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-1'));
    await flush();
    expect(fake.calls).toContain('answerPrompt:key-h:t1:42:1:3');
    expect(screen.getByTestId('prompt-status-sent').props.children).toBe(strings.prompt.sent);
    // Once typed, the buttons stay off until the list clears or replaces the prompt.
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('answerPrompt'))).toHaveLength(1);
  });

  it("Codex's MCP tool approval: four buttons, the fourth answers option 3", async () => {
    // As the Daemon reads Codex 0.175's form (Ottiri core prompt.rs, CODEX_MCP_OPTIONS).
    const mcp: PermissionPrompt = {
      id: 7,
      text: 'Field 1/1\nAllow the ottiri MCP server to run tool "ottiri_send"?\ntarget: 9d044a85',
      options: ['Allow', 'Allow for this session', 'Always allow', 'Cancel'],
    };
    const { fake } = setup(mcp);
    for (const [i, label] of mcp.options.entries()) {
      const b = screen.getByTestId(`prompt-option-${i}`);
      expect(b.props.accessibilityLabel).toBe(strings.prompt.a11y.option(label, i + 1, 4));
      expect(screen.getByText(label)).toBeTruthy();
    }
    expect(screen.queryByTestId('prompt-option-4')).toBeNull();
    fireEvent.press(screen.getByTestId('prompt-option-3'));
    await flush();
    expect(fake.calls).toContain('answerPrompt:key-h:t1:7:3:3');
  });

  it('buttons are off while sending', async () => {
    const { fake } = setup();
    fake.answerResult = 'hold';
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    expect(screen.getByText(strings.prompt.sending)).toBeTruthy();
    expect(screen.getByTestId('prompt-option-2').props.accessibilityState).toMatchObject({ disabled: true });
    fireEvent.press(screen.getByTestId('prompt-option-2'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('answerPrompt'))).toEqual(['answerPrompt:key-h:t1:42:0:3']);
    await act(async () => fake.releaseAnswer('answered'));
    expect(screen.getByTestId('prompt-status-sent')).toBeTruthy();
  });

  it.each(['light', 'dark'] as const)('%s options use readable neutral text while sending, sent and already answered', async mode => {
    appearanceNative.reset(mode);
    const palette = palettes[mode];
    const { fake } = setup();
    expect(screen.getByText(prompt.options[0])).toHaveStyle({ color: palette.text });
    expect(screen.getByTestId('prompt-option-0')).toHaveStyle({ backgroundColor: palette.surface2, borderColor: palette.border });
    fake.answerResult = 'hold';
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    expect(screen.getByText(strings.prompt.sending)).toHaveStyle({ color: palette.text2 });
    for (let i = 1; i < prompt.options.length; i++) {
      expect(screen.getByText(prompt.options[i])).toHaveStyle({ color: palette.text2 });
      expect(screen.getByTestId(`prompt-option-${i}`)).toHaveStyle({ borderColor: palette.surface2 });
    }
    await act(async () => fake.releaseAnswer('answered'));
    for (const label of prompt.options) expect(screen.getByText(label)).toHaveStyle({ color: palette.text2 });
    screen.unmount();
    const already = setup();
    already.fake.answerResult = 'already-answered';
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    for (const [i, label] of prompt.options.entries()) {
      expect(screen.getByText(label)).toHaveStyle({ color: palette.text2 });
      expect(screen.getByTestId(`prompt-option-${i}`)).toHaveStyle({ borderColor: palette.surface2 });
      expect(screen.getByTestId(`prompt-option-${i}`).props.accessibilityState.disabled).toBe(true);
    }
  });

  it('already answered, uncertain, offline and refused', async () => {
    const cases = [
      ['already-answered', 'prompt-status-already', strings.prompt.alreadyAnswered],
      [{ failure: { kind: 'indeterminate', reason: 'timeout' } }, 'prompt-status-uncertain', strings.prompt.uncertain],
      [{ failure: { kind: 'host-offline' } }, 'prompt-status-offline', strings.prompt.offline],
      [{ failure: { kind: 'stale', reason: 'session' } }, 'prompt-status-offline', strings.prompt.offline],
      [
        { failure: { kind: 'daemon', message: 'no', forbidden: false, indeterminate: false } },
        'prompt-status-failed',
        strings.prompt.failed('no'),
      ],
    ] as const;
    for (const [result, id, text] of cases) {
      const { fake } = setup();
      fake.answerResult = result as never;
      fireEvent.press(screen.getByTestId('prompt-option-0'));
      await flush();
      expect(screen.getByTestId(id).props.children).toBe(text);
      screen.unmount();
    }
  });

  it('after an uncertain answer the buttons work again', async () => {
    const { fake } = setup();
    fake.answerResult = { failure: { kind: 'indeterminate', reason: 'ended' } };
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    fake.answerResult = 'answered';
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('answerPrompt'))).toHaveLength(2);
  });

  it('a new prompt id starts over', async () => {
    const { fake, rerender, h } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    expect(screen.getByTestId('prompt-status-sent')).toBeTruthy();
    rerender(terminal('t1', { agentStatus: 'needs-you', prompt: { ...prompt, id: 43 } }), h);
    expect(screen.queryByTestId('prompt-status-sent')).toBeNull();
    fireEvent.press(screen.getByTestId('prompt-option-2'));
    await flush();
    expect(fake.calls).toContain('answerPrompt:key-h:t1:43:2:3');
  });

  it('answered from here: when the list drops the prompt before the agent reports, it says sent', async () => {
    const { rerender, h } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you' }), h);
    expect(screen.getByTestId('prompt-waiting-sent').props.children).toBe(strings.prompt.sent);
  });

  it('"sent" ends with the episode: working, then a new needs-you without details, is waiting', async () => {
    const { rerender, h } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you' }), h);
    expect(screen.getByTestId('prompt-waiting-sent')).toBeTruthy();
    rerender(terminal('t1', { agentStatus: 'working', statusAtMs: 2 }), h);
    expect(screen.queryByTestId('prompt-card-waiting')).toBeNull();
    rerender(terminal('t1', { agentStatus: 'needs-you', statusAtMs: 3 }), h);
    expect(screen.getByTestId('prompt-waiting').props.children).toBe(strings.prompt.waiting);
    expect(screen.queryByTestId('prompt-waiting-sent')).toBeNull();
  });

  it('"sent" ends with a new needs-you edge even without a working in between', async () => {
    const { rerender, h } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you', statusAtMs: 5 }), h);
    expect(screen.getByTestId('prompt-waiting')).toBeTruthy();
  });

  it('"sent" ends with the Host session (a reconnect)', async () => {
    const { rerender, h } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you' }), { ...h, sessionEpoch: 4 });
    expect(screen.getByTestId('prompt-waiting')).toBeTruthy();
    // And it does not come back with the old session's number.
    rerender(terminal('t1', { agentStatus: 'needs-you' }), h);
    expect(screen.getByTestId('prompt-waiting')).toBeTruthy();
  });

  it('"sent" ends when another prompt appears, and does not come back after it', async () => {
    const { rerender, h } = setup();
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you', prompt: { ...prompt, id: 50 } }), h);
    expect(screen.queryByTestId('prompt-status-sent')).toBeNull();
    rerender(terminal('t1', { agentStatus: 'needs-you' }), h);
    expect(screen.getByTestId('prompt-waiting')).toBeTruthy();
  });

  it('a prolonged needs-you without details: "sent" for at most SENT_RETAIN_MS, then waiting', async () => {
    jest.useFakeTimers();
    try {
      const { rerender, h } = setup();
      fireEvent.press(screen.getByTestId('prompt-option-0'));
      await flush();
      rerender(terminal('t1', { agentStatus: 'needs-you' }), h);
      expect(screen.getByTestId('prompt-waiting-sent')).toBeTruthy();
      act(() => jest.advanceTimersByTime(SENT_RETAIN_MS - 1000));
      expect(screen.getByTestId('prompt-waiting-sent')).toBeTruthy();
      act(() => jest.advanceTimersByTime(1001));
      expect(screen.getByTestId('prompt-waiting').props.children).toBe(strings.prompt.waiting);
    } finally {
      jest.useRealTimers();
    }
  });

  it('nine long options: the whole card scrolls inside a bounded height, every option reachable', () => {
    const long = (i: number) => `${i + 1} ${'a long option label that goes on '.repeat(4)}`.slice(0, 100);
    const options = Array.from({ length: 9 }, (_, i) => long(i));
    setup({ id: 77, text: 'x'.repeat(500), options });
    const card = screen.getByTestId('prompt-card');
    const style = Object.assign({}, ...[card.props.style].flat(Infinity).filter(Boolean));
    expect(style.maxHeight).toBe(Math.floor(Dimensions.get('window').height * CARD_MAX_SHARE));
    // Text and every option are inside the one ScrollView of the card.
    const scroll = screen.UNSAFE_getByType(ScrollView);
    expect(scroll.props.testID).toBe('prompt-scroll');
    for (let i = 0; i < 9; i++) {
      const b = screen.getByTestId(`prompt-option-${i}`);
      type Node = { parent: Node | null; props: { testID?: string } };
      let n: Node | null = b as unknown as Node;
      while (n && n.props.testID !== 'prompt-scroll') {
        n = n.parent;
      }
      expect(n).not.toBeNull();
      expect(b.props.accessibilityLabel).toBe(strings.prompt.a11y.option(options[i], i + 1, 9));
    }
    expect(screen.getByTestId('prompt-text').props.children).toBe('x'.repeat(500));
  });

  it('not after a refusal: then the prompt is simply not available here', async () => {
    const { fake, rerender, h } = setup();
    fake.answerResult = 'already-answered';
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you' }), h);
    expect(screen.getByTestId('prompt-waiting')).toBeTruthy();
  });

  it('an answer that ends after the prompt changed does not mark the new one', async () => {
    const { fake, rerender, h } = setup();
    fake.answerResult = 'hold';
    fireEvent.press(screen.getByTestId('prompt-option-0'));
    await flush();
    rerender(terminal('t1', { agentStatus: 'needs-you', prompt: { ...prompt, id: 44 } }), h);
    await act(async () => fake.releaseAnswer('already-answered'));
    expect(screen.queryByTestId('prompt-status-already')).toBeNull();
    expect(screen.getByTestId('prompt-option-0').props.accessibilityState).toMatchObject({ disabled: false });
  });

  it('a text-only prompt: its text and Open terminal', () => {
    const onTerminal = jest.fn();
    setup({ ...prompt, options: [] }, {}, onTerminal);
    expect(screen.getByTestId('prompt-text').props.children).toBe(prompt.text);
    expect(screen.getByTestId('prompt-why').props.children).toBe(strings.prompt.unrecognised);
    expect(screen.queryByTestId('prompt-option-0')).toBeNull();
    fireEvent.press(screen.getByTestId('prompt-open-terminal'));
    expect(onTerminal).toHaveBeenCalledTimes(1);
  });

  it('offline: the text, the notice, no buttons', () => {
    setup(prompt, { session: { kind: 'offline' } }, () => {});
    expect(screen.getByTestId('prompt-why').props.children).toBe(strings.prompt.offline);
    expect(screen.queryByTestId('prompt-option-0')).toBeNull();
  });

  it('waiting without details; no Terminal View: answer on the computer', () => {
    setup(null, {}, () => {});
    expect(screen.getByTestId('prompt-waiting').props.children).toBe(strings.prompt.waiting);
    expect(screen.getByTestId('prompt-open-terminal')).toBeTruthy();
    screen.unmount();
    setup(null, { features: { chatView: true, terminalView: false, newChat: true, relaunch: true, promptButtons: false, reply: true, pastSessions: true, photo: true, atomicResume: true, push: true } });
    expect(screen.queryByTestId('prompt-open-terminal')).toBeNull();
    expect(screen.getByTestId('prompt-on-computer').props.children).toBe(strings.prompt.answerOnComputer);
  });
});
