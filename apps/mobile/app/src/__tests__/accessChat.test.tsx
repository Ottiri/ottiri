// Agent access in the Chat View: the request card (never a Permission
// Prompt: no option buttons, it only opens Agent access), a message another agent sent (its
// sender instead of You, its sender line hidden), the left-in-input notice, the header marks,
// and the Agent access item in the Terminal actions.
import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { Text } from 'react-native';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import TerminalScreen from '../app/terminal/[host]/[id]';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { ChatEvent, Host, Rights, Terminal } from '../ring/types';
import { strings } from '../strings';
import { clearReplies } from '../ui/replyStore';
import { BEE, fromAgent, uncertain } from '../../test/chat';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

jest.mock('../security/AppLockProvider', () => ({
  useAppLock: () => ({ locked: false, isLocked: () => false }),
}));

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const streaming = { version: '1', protocol: 1, capabilities: ['session.stream'] };

afterEach(() => clearReplies());

function rights(over: Partial<Rights> = {}): Rights {
  return { links: [], inbound: [], control: false, requests: [], answered: [], ...over };
}

function start(hosts: Host[]) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(hosts));
  renderRouter(
    {
      _layout: () => (
        <AppearanceProvider>
          <ChatPreferencesProvider>
            <RingProvider client={fake}>
              <Stack />
            </RingProvider>
          </ChatPreferencesProvider>
        </AppearanceProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': () => <Text>terminal view</Text>,
      'terminal/[host]/[id]/access': () => <Text>access screen</Text>,
      inbox: () => <Text>inbox</Text>,
    },
    { initialUrl: '/terminal/key-h/t1' },
  );
  return fake;
}

const one = (t: Terminal, over: Partial<Host> = {}) => [
  host('h', online, ready, [t, terminal('B', { customTitle: 'Bee' })], { daemon: streaming, ...over }),
];

function emit(fake: FakeRingClient, e: ChatEvent) {
  act(() => fake.emitChat('key-h', 't1', e));
}

describe('the request card', () => {
  it('names the request and only opens Agent access: no option buttons, no prompt styling', () => {
    const t = terminal('t1', {
      customTitle: 'Holder',
      rights: rights({ requests: [{ id: 'q', right: { kind: 'link', target: { terminal: 'B' }, answerPrompts: false }, atMs: 5 }] }),
    });
    start(one(t));
    expect(screen.getByTestId('access-request-card-title').props.children).toBe(strings.chat.requestCard.title('Holder'));
    expect(screen.getByTestId('access-request-card-right').props.children).toBe(strings.access.request.link('Bee'));
    // Nothing to give or decline here, and none of the Permission Prompt's parts.
    expect(screen.queryByText(strings.access.request.grant)).toBeNull();
    expect(screen.queryByText(strings.access.request.decline)).toBeNull();
    expect(screen.queryByTestId('prompt-card')).toBeNull();
    fireEvent.press(screen.getByTestId('access-request-card-open'));
    expect(screen).toHavePathname('/terminal/key-h/t1/access');
  });

  it('is not there without a request, or on a Host without rights', () => {
    start(one(terminal('t1', { rights: rights({ control: true }) })));
    expect(screen.queryByTestId('access-request-card')).toBeNull();
  });

  it('the header marks the access', () => {
    const t = terminal('t1', {
      rights: rights({ control: true, links: [{ target: { terminal: 'B' }, answerPrompts: false, by: { kind: 'desktop' }, atMs: 1 }] }),
    });
    start(one(t));
    expect(screen.getByTestId('access-marks')).toBeTruthy();
    expect(screen.getByText(strings.access.mark.control)).toBeTruthy();
    expect(screen.getByText(strings.access.mark.links(1))).toBeTruthy();
  });
});

describe('agent messages', () => {
  it('show their sender; an uncertain one stays whole', () => {
    const fake = start(one(terminal('t1')));
    emit(fake, { kind: 'reset', session: 's', hasOlder: false, entries: [fromAgent('please review', 'f'), uncertain('maybe', 'u')] });
    emit(fake, { kind: 'state', state: { kind: 'live' } });
    expect(screen.getByTestId('chat-agent-message-label-f').props.children).toBe(
      strings.chat.agentMessage.label('Bee', strings.agentName.claude, 'laptop'),
    );
    expect(screen.getByText('please review')).toBeTruthy();
    expect(screen.queryByText(/Message from "Bee".*please review/)).toBeNull();
    expect(screen.getByTestId('chat-user-u')).toBeTruthy();
    expect(screen.getByText(/Message from "Bee"[^]*maybe/)).toBeTruthy();
  });

  it('left in the input box: a notice until the next event for it, or dismissed', () => {
    const fake = start(one(terminal('t1')));
    emit(fake, { kind: 'state', state: { kind: 'live' } });
    emit(fake, { kind: 'agent-send', reply: 'r1', from: BEE, leftInInput: true });
    expect(screen.getByText(strings.chat.leftInInput.title)).toBeTruthy();
    emit(fake, { kind: 'agent-send', reply: 'r1', from: BEE, leftInInput: false });
    expect(screen.queryByTestId('chat-left-in-input')).toBeNull();
    emit(fake, { kind: 'agent-send', reply: 'r2', from: BEE, leftInInput: true });
    fireEvent.press(screen.getByTestId('chat-left-in-input-dismiss'));
    expect(screen.queryByTestId('chat-left-in-input')).toBeNull();
    // The core keeps the notice per Terminal and session: the dismissal reaches it.
    expect(fake.calls.filter((c) => c.startsWith('dismissLeftInInput:'))).toHaveLength(1);
  });
});

describe('the Terminal actions', () => {
  it('offer Agent access for an agent on a Host with rights', () => {
    start(one(terminal('t1', { rights: rights({ control: true }) })));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    expect(screen.getByTestId('access-open-marks').props.children).toBe(strings.access.mark.control);
    fireEvent.press(screen.getByTestId('access-open'));
    expect(screen).toHavePathname('/terminal/key-h/t1/access');
  });

  it('not on a Host without agent.control', () => {
    start(one(terminal('t1'), { features: featuresWithout('rights', 'rightsEdit') }));
    fireEvent.press(screen.getByTestId('terminal-actions'));
    expect(screen.queryByTestId('access-open')).toBeNull();
  });
});
