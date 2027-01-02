import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Notice } from '../ring/types';
import { AppearanceProvider } from '../theme/AppearanceProvider';
import { Told } from '../ui/Told';
import { terminal } from '../../test/fixtures';

const notice = (id: string, kind: Notice['kind'], title: string, below: string[], gap = false): Notice => ({ id, kind, atMs: 1, seen: true, title, below, gap });

async function open(notices: Notice[], agentWords = true) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.agentWords = agentWords;
  render(<AppearanceProvider><RingProvider client={fake}><Told hostKey="h" terminal={terminal('t', { notices })} /></RingProvider></AppearanceProvider>);
  await act(async () => {});
  return fake;
}

it('an open session shows all that its agent needs, each with its own Done', async () => {
  const fake = await open([notice('a', 'needed', 'Import needs you', ['Accept it.']), notice('b', 'needed', 'Import needs you', ['Plug it in.'])]);
  expect(screen.getByText('Accept it.')).toBeTruthy();
  expect(screen.getByText('Plug it in.')).toBeTruthy();
  fireEvent.press(screen.getAllByTestId('told-done')[1]);
  expect(fake.calls.filter((c) => c.startsWith('noticeSeen'))).toEqual(['noticeSeen:h:t:b:done']);
});

it('a result has the age of its words and what is missing, without the words when they are off', async () => {
  const lost = 'Work finished, but Tester was closed before';
  const over = notice('a', 'finished', lost, ['14:30: Ship it'], true);
  await open([over]);
  expect(screen.getByText(lost)).toBeTruthy();
  expect(screen.getByText('14:30: Ship it')).toBeTruthy();
  screen.unmount();
  await open([over], false);
  expect(screen.getByText(lost)).toBeTruthy();
  expect(screen.queryByText('14:30: Ship it')).toBeNull();
  screen.unmount();
  await open([{ ...over, title: 'Import', gap: false }]);
  expect(screen.getByText('14:30: Ship it')).toBeTruthy();
});
