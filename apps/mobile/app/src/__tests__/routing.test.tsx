import { Slot } from 'expo-router';
import { renderRouter, screen } from 'expo-router/testing-library';
import { Text } from 'react-native';
import Index from '../app/index';
import { RingProvider, routeFor } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { DeviceStatus } from '../ring/types';

function start(status: DeviceStatus) {
  const fake = new FakeRingClient();
  fake.deviceStatus = status;
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <Slot />
        </RingProvider>
      ),
      index: Index,
      pair: () => <Text>pair screen</Text>,
      inbox: () => <Text>inbox screen</Text>,
      recover: () => <Text>recover screen</Text>,
    },
    { initialUrl: '/' },
  );
  return fake;
}

describe('routing', () => {
  it('sends an unpaired phone to pairing', () => {
    start({ kind: 'unpaired' });
    expect(screen).toHavePathname('/pair');
  });

  it('sends a paired phone to the Inbox and connects', () => {
    const fake = start({ kind: 'paired', ring: fakeSummary, protection: 'tee' });
    expect(screen).toHavePathname('/inbox');
    expect(fake.calls).toContain('connect');
  });

  it('sends a phone whose keys are gone to recovery', () => {
    start({ kind: 'keys-unavailable' });
    expect(screen).toHavePathname('/recover');
  });

  it('routeFor is total', () => {
    expect(routeFor({ kind: 'unpaired' })).toBe('/pair');
  });
});
