// A photo to an agent from the Chat View, with picking and preparing mocked: the
// button follows `features.photo`; the photo goes with Send, with or without a caption; a
// not-sent reply's photo goes back into the box; its file is deleted only once nothing holds
// it; and a camera that is off, or a photo too large, says so and sends nothing.
import { Stack } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import { Linking, Text } from 'react-native';
import TerminalScreen from '../app/terminal/[host]/[id]';
import type { PickResult, PrepareResult } from '../photo/pick';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host } from '../ring/types';
import { strings } from '../strings';
import type { PhotoAttachment } from '../ui/photo';
import { clearReplies, getReplies } from '../ui/replyStore';
import { user } from '../../test/chat';
import { featuresWithout, host, snap, terminal } from '../../test/fixtures';

const mockPick: { next: PickResult; sources: string[] } = {
  next: { kind: 'cancelled' },
  sources: [],
};
const mockPrepare: { next: PrepareResult; seen: string[] } = { next: { kind: 'failed' }, seen: [] };
jest.mock('../photo/pick', () => ({
  pickPhoto: async (source: string) => {
    mockPick.sources.push(source);
    return mockPick.next;
  },
  preparePhoto: async (p: { uri: string }) => {
    mockPrepare.seen.push(p.uri);
    return mockPrepare.next;
  },
}));
const mockDeleted: string[] = [];
jest.mock('../photo/files', () => ({ deletePhotoFile: (uri: string) => mockDeleted.push(uri) }));

const online = { kind: 'online' as const, since: 1 };
const ready = { kind: 'ready' as const };
const streaming = { version: '1', protocol: 1, capabilities: ['session.stream'] };
const p = strings.chat.photo;
const r = strings.chat.reply;

let n = 0;
function photo(): PhotoAttachment {
  n += 1;
  return { b64: `/9j/${n}`, uri: `file:///cache/ImageManipulator/${n}.jpg`, width: 2048, height: 1536 };
}

function start(over: Partial<Host> = {}) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  const t = terminal('t1', { agentStatus: 'finished' });
  fake.emit(snap([host('h', online, ready, [t], { daemon: streaming, sessionEpoch: 5, ...over })]));
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <Stack />
        </RingProvider>
      ),
      'terminal/[host]/[id]': TerminalScreen,
      'terminal/[host]/[id]/raw': () => <Text>terminal view</Text>,
    },
    { initialUrl: '/terminal/key-h/t1' },
  );
  act(() => fake.emitChat('key-h', 't1', { kind: 'state', state: { kind: 'live' } }));
  act(() => fake.emitChat('key-h', 't1', { kind: 'reset', session: 's', hasOlder: false, entries: [user('hi', 'u1')] }));
  return fake;
}

const settle = () => act(async () => {});
const press = (id: string) => fireEvent.press(screen.getByTestId(id));
const sendState = () => screen.getByTestId('chat-send').props.accessibilityState;

/** Attaches a prepared photo from `source` through the sheet. */
async function attach(source: 'camera' | 'library' = 'library'): Promise<PhotoAttachment> {
  const ph = photo();
  mockPick.next = { kind: 'picked', photo: { uri: 'file:///cache/ImagePicker/x.jpg', width: 4032, height: 3024 } };
  mockPrepare.next = { kind: 'ok', photo: ph };
  press('chat-photo');
  expect(screen.getByTestId('chat-photo-sheet')).toBeTruthy();
  press(source === 'camera' ? 'chat-photo-camera' : 'chat-photo-library');
  await settle();
  return ph;
}

beforeEach(() => {
  clearReplies();
  mockDeleted.length = 0;
  mockPick.sources = [];
  mockPrepare.seen = [];
});

describe('a photo to the agent', () => {
  it('no button without features.photo; text replies still go', () => {
    start({ features: featuresWithout('terminalView', 'photo') });
    expect(screen.queryByTestId('chat-photo')).toBeNull();
    expect(screen.getByTestId('chat-compose')).toBeTruthy();
  });

  it('library → chip → Send: the reply goes with the photo and its caption', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    expect(screen.getByTestId('chat-photo').props.accessibilityLabel).toBe(p.attach);
    const ph = await attach('library');
    expect(mockPick.sources).toEqual(['library']);
    expect(mockPrepare.seen).toEqual(['file:///cache/ImagePicker/x.jpg']);
    expect(screen.getByTestId('chat-photo-chip')).toBeTruthy();
    expect(screen.queryByTestId('chat-photo-preparing')).toBeNull();
    fireEvent.changeText(screen.getByTestId('chat-compose'), 'what is this');
    fake.sendReplyResult = 'hold';
    press('chat-send');
    await settle();
    expect(fake.calls).toContain('reply:key-h:t1:what is this:5:photo');
    expect(fake.replyPhotos).toEqual([{ b64: ph.b64 }]);
    // The box is empty; the bubble shows the photo while it uploads.
    expect(screen.queryByTestId('chat-photo-chip')).toBeNull();
    expect(screen.getByTestId(/^chat-pending-photo-/).props.source).toEqual({ uri: ph.uri });
    expect(screen.getByTestId(/^chat-pending-state-/).props.children).toBe(p.uploading);
    await act(async () => fake.releaseReply());
    expect(screen.getByTestId(/^chat-pending-state-/).props.children).toBe(r.sent);
    // The bubble still needs the thumbnail: nothing deleted yet.
    expect(mockDeleted).toEqual([]);
    // The conversation shows it: the bubble goes, and the photo's file with it.
    act(() => fake.emitChat('key-h', 't1', { kind: 'append', entries: [user('[image]\n\nwhat is this', 'u2')] }));
    expect(screen.queryByTestId(/^chat-pending-/)).toBeNull();
    expect(mockDeleted).toEqual([ph.uri]);
  });

  it('a photo without a caption can be sent', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    expect(sendState()).toEqual({ disabled: true });
    await attach('camera');
    expect(mockPick.sources).toEqual(['camera']);
    expect(sendState()).toEqual({ disabled: false });
    press('chat-send');
    await settle();
    expect(fake.calls).toContain('reply:key-h:t1::5:photo');
  });

  it('the chip is removed: its file goes, nothing is sent', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    const ph = await attach();
    press('chat-photo-remove');
    expect(screen.queryByTestId('chat-photo-chip')).toBeNull();
    expect(mockDeleted).toEqual([ph.uri]);
    expect(sendState()).toEqual({ disabled: true });
    expect(fake.calls.filter((c) => c.startsWith('reply:'))).toEqual([]);
  });

  it('camera access off: the hint, and Settings when only they can turn it on', async () => {
    start({ features: featuresWithout('terminalView') });
    const open = jest.spyOn(Linking, 'openSettings').mockResolvedValue();
    mockPick.next = { kind: 'denied', canAskAgain: true };
    press('chat-photo');
    press('chat-photo-camera');
    await settle();
    expect(screen.getByTestId('chat-photo-hint').props.children).toBe(p.cameraDenied);
    expect(screen.queryByTestId('chat-photo-settings')).toBeNull();
    mockPick.next = { kind: 'denied', canAskAgain: false };
    press('chat-photo');
    press('chat-photo-camera');
    await settle();
    press('chat-photo-settings');
    expect(open).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('chat-photo-chip')).toBeNull();
    expect(mockPrepare.seen).toEqual([]);
    open.mockRestore();
  });

  it('too large to prepare: says so, attaches and sends nothing', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    mockPick.next = { kind: 'picked', photo: { uri: 'file:///cache/ImagePicker/x.jpg', width: 9000, height: 9000 } };
    mockPrepare.next = { kind: 'too-large' };
    press('chat-photo');
    press('chat-photo-library');
    await settle();
    expect(screen.getByTestId('chat-photo-hint').props.children).toBe(p.tooLarge);
    expect(screen.queryByTestId('chat-photo-chip')).toBeNull();
    expect(sendState()).toEqual({ disabled: true });
    mockPrepare.next = { kind: 'failed' };
    press('chat-photo');
    press('chat-photo-library');
    await settle();
    expect(screen.getByTestId('chat-photo-hint').props.children).toBe(p.failed);
    expect(fake.calls.filter((c) => c.startsWith('reply:'))).toEqual([]);
  });

  it('not sent: the photo goes back into the box with its text; sending it again is the retry', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    const ph = await attach();
    fireEvent.changeText(screen.getByTestId('chat-compose'), 'look');
    fake.sendReplyResult = { failure: { kind: 'host-offline' } };
    press('chat-send');
    await settle();
    expect(screen.getByTestId(/^chat-pending-state-/).props.children).toBe(r.notSent);
    expect(screen.getByTestId('chat-photo-chip')).toBeTruthy();
    expect(getReplies('key-h', 't1').photo).toBe(ph);
    expect(screen.getByTestId('chat-compose').props.value).toBe('look');
    expect(mockDeleted).toEqual([]);
    fake.sendReplyResult = 'ok';
    press('chat-send');
    await settle();
    expect(fake.calls.filter((c) => c === 'reply:key-h:t1:look:5:photo')).toHaveLength(2);
    // One bubble: the retry, not a second reply.
    expect(screen.getAllByTestId(/^chat-pending-state-/).map((x) => x.props.children)).toEqual([r.sent]);
    expect(mockDeleted).toEqual([]);
  });

  it('unknown outcome: the photo is not put back; Edit gives the text back and lets the photo go', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    const ph = await attach();
    fireEvent.changeText(screen.getByTestId('chat-compose'), 'maybe');
    fake.sendReplyResult = { failure: { kind: 'indeterminate', reason: 'unconfirmed' } };
    press('chat-send');
    await settle();
    expect(screen.getByTestId(/^chat-pending-state-/).props.children).toBe(r.unknown);
    expect(screen.queryByTestId('chat-photo-chip')).toBeNull();
    expect(screen.getByTestId(/^chat-pending-photo-/)).toBeTruthy();
    press(screen.getByTestId(/^chat-pending-edit-/).props.testID);
    expect(screen.getByTestId('chat-compose').props.value).toBe('maybe');
    expect(screen.queryByTestId('chat-photo-chip')).toBeNull();
    expect(mockDeleted).toEqual([ph.uri]);
  });

  it('the Host has no photos: the reply says so', async () => {
    const fake = start({ features: featuresWithout('terminalView') });
    await attach();
    fake.sendReplyResult = { failure: { kind: 'unsupported', capability: 'x' } };
    press('chat-send');
    await settle();
    expect(screen.getByTestId(/^chat-pending-why-/).props.children).toBe(p.unsupported('h'));
  });

  it('Forget: every photo file goes', async () => {
    start({ features: featuresWithout('terminalView') });
    const ph = await attach();
    act(() => clearReplies());
    expect(mockDeleted).toEqual([ph.uri]);
  });
});
