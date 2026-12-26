import { act, render, screen } from '@testing-library/react-native';
import { Text } from 'react-native';
import type { Entitlement, Snapshot } from '../ring/types';
import { useHostedHold } from '../ui/useHostedHold';
import { snap } from '../../test/fixtures';

const T = 1_800_000_000_000;
const EXP = T / 1000 + 60;
const ent: Entitlement = {
  token: 't',
  tier: 'hosted',
  purchaseRef: 'play:a',
  issuedAt: T / 1000 - 60,
  expiresAt: EXP,
  verified: true,
  expired: false,
  hostedUntil: EXP,
};

let afterRender: (() => void) | null = null;

function Probe({ s }: { s: Snapshot }) {
  const hold = useHostedHold(s);
  const f = afterRender;
  afterRender = null;
  f?.();
  return <Text testID="hold">{String(hold)}</Text>;
}

describe('useHostedHold', () => {
  beforeEach(() => {
    jest.useFakeTimers({ now: T });
  });
  afterEach(() => {
    act(() => jest.runOnlyPendingTimers());
    jest.useRealTimers();
  });

  it('turns true at the Hosted expiry', () => {
    render(<Probe s={snap([], { relayHosted: true, entitlement: ent })} />);
    expect(screen.getByTestId('hold')).toHaveTextContent('false');
    act(() => jest.advanceTimersByTime(61_000));
    expect(screen.getByTestId('hold')).toHaveTextContent('true');
  });

  it('an expiry between the render and its effect still shows', () => {
    // Rendered just before the expiry; the clock passes it before the effect runs.
    afterRender = () => jest.setSystemTime(EXP * 1000 + 1);
    render(<Probe s={snap([], { relayHosted: true, entitlement: ent })} />);
    expect(screen.getByTestId('hold')).toHaveTextContent('true');
  });
});
