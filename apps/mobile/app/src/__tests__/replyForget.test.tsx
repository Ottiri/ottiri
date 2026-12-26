import { act, render } from '@testing-library/react-native';
import { RingProvider, useRing } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import { clearReplies, getReplies, sendDraft, setDraft } from '../ui/replyStore';
import { snap } from '../../test/fixtures';

const settle = () => act(async () => {});

describe('replies and the Ring', () => {
  beforeEach(() => clearReplies());

  it('Forget clears drafts and replies; a late outcome brings nothing back; re-pairing starts empty', async () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    let refresh: () => unknown = () => undefined;
    function Probe() {
      refresh = useRing().refresh;
      return null;
    }
    render(
      <RingProvider client={fake}>
        <Probe />
      </RingProvider>,
    );
    fake.sendReplyResult = 'hold';
    setDraft('h', 't', 'sent before');
    sendDraft({ client: fake, hostKey: 'h', terminalId: 't', sessionEpoch: 1 });
    setDraft('h', 't', 'a draft');
    expect(getReplies('h', 't').pending).toHaveLength(1);
    // Forget: the status goes unpaired.
    await fake.forget();
    fake.deviceStatus = { kind: 'unpaired' };
    act(() => {
      refresh();
    });
    expect(getReplies('h', 't')).toMatchObject({ draft: '', pending: [] });
    fake.releaseReply({ failure: { kind: 'host-offline' } });
    await settle();
    expect(getReplies('h', 't')).toMatchObject({ draft: '', pending: [], notice: null });
    // Paired again (another Ring): nothing from before.
    fake.deviceStatus = { kind: 'paired', ring: { ...fakeSummary, ringId: 'another' }, protection: 'tee' };
    act(() => {
      refresh();
    });
    expect(getReplies('h', 't').draft).toBe('');
  });

  it('this phone removed from the Ring clears them too', () => {
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    render(<RingProvider client={fake}>{null}</RingProvider>);
    setDraft('h', 't', 'a draft');
    act(() => fake.emit(snap([], { link: { kind: 'removed', error: 'removed' } })));
    expect(getReplies('h', 't').draft).toBe('');
  });
});
