import { act, render } from '@testing-library/react-native';
import { AppState, Text, type AppStateStatus } from 'react-native';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';

let handler: ((s: AppStateStatus) => void) | null = null;
const remove = jest.fn();

beforeEach(() => {
  handler = null;
  remove.mockClear();
  jest.spyOn(AppState, 'addEventListener').mockImplementation((_type, h) => {
    handler = h as (s: AppStateStatus) => void;
    return { remove } as unknown as ReturnType<typeof AppState.addEventListener>;
  });
});

afterEach(() => {
  jest.restoreAllMocks();
});

function setState(s: unknown) {
  (AppState as { currentState: unknown }).currentState = s;
}

function start(paired = true) {
  const fake = new FakeRingClient();
  if (paired) {
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  }
  const r = render(
    <RingProvider client={fake}>
      <Text>app</Text>
    </RingProvider>,
  );
  return { fake, ...r };
}

const lifecycle = (fake: FakeRingClient) => fake.calls.filter((c) => c === 'connect' || c === 'disconnect');

async function change(s: AppStateStatus) {
  await act(async () => {
    handler?.(s);
  });
}

describe('Relay sessions only in the foreground', () => {
  it('connects when paired and active', () => {
    setState('active');
    const { fake } = start();
    expect(lifecycle(fake)).toEqual(['connect']);
  });

  it('never connects while inactive or in an unknown state', async () => {
    for (const s of ['inactive', 'unknown', undefined, null, 'background']) {
      setState(s);
      const { fake, unmount } = start();
      expect(lifecycle(fake)).toEqual([]);
      await change('inactive');
      expect(lifecycle(fake)).toEqual([]);
      await change('active');
      expect(lifecycle(fake)).toEqual(['connect']);
      unmount();
    }
  });

  it('disconnects in the background, keeps the connection while inactive, connects again when active', async () => {
    setState('active');
    const { fake } = start();
    // The connect completes: established.
    await act(async () => {});
    await change('inactive');
    expect(lifecycle(fake)).toEqual(['connect']);
    await change('background');
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect']);
    await change('active');
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect', 'connect']);
  });

  it('push foreground follows active alone: inactive is not in front but keeps the connection', async () => {
    setState('active');
    const { fake } = start();
    await act(async () => {});
    expect(fake.foregroundCalls).toEqual([true]);
    expect(fake.calls.indexOf('setForeground:true')).toBeLessThan(fake.calls.indexOf('connect'));
    await change('inactive');
    expect(fake.foregroundCalls).toEqual([true, false]);
    expect(lifecycle(fake)).toEqual(['connect']);
    await change('active');
    expect(fake.foregroundCalls).toEqual([true, false, true]);
    await change('background');
    expect(fake.foregroundCalls).toEqual([true, false, true, false]);
    // Started while not active: not in front.
    setState('inactive');
    const second = start();
    expect(second.fake.foregroundCalls).toEqual([false]);
  });

  it('a background during a pending connect disconnects, and nothing reconnects', async () => {
    setState('active');
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    fake.holdConnect = true;
    render(
      <RingProvider client={fake}>
        <Text>app</Text>
      </RingProvider>,
    );
    expect(lifecycle(fake)).toEqual(['connect']);
    await change('background');
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect']);
    await act(async () => {
      fake.releaseConnect();
    });
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect']);
  });

  it('an inactive during a pending connect cancels it; an established connection stays', async () => {
    setState('active');
    const fake = new FakeRingClient();
    fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
    fake.holdConnect = true;
    render(
      <RingProvider client={fake}>
        <Text>app</Text>
      </RingProvider>,
    );
    expect(lifecycle(fake)).toEqual(['connect']);
    await change('inactive');
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect']);
    await act(async () => {
      fake.releaseConnect();
    });
    // Back to active: a new connect, which completes; inactive now keeps it.
    fake.holdConnect = false;
    await change('active');
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect', 'connect']);
    await change('inactive');
    expect(lifecycle(fake)).toEqual(['connect', 'disconnect', 'connect']);
  });

  it('never connects an unpaired phone', async () => {
    setState('active');
    const { fake } = start(false);
    await change('active');
    expect(lifecycle(fake)).toEqual([]);
  });

  it('removes its listener when unmounted', () => {
    setState('active');
    const { unmount } = start();
    unmount();
    expect(remove).toHaveBeenCalled();
  });
});
