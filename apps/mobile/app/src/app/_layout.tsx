import { useState } from 'react';
import { FakeRingClient } from '../ring/fake';
import { RingLayout } from '../ring/layout';
import type { RingClient } from '../ring/types';

function createClient(): RingClient {
  if (process.env.EXPO_PUBLIC_FAKE_RING === '1') {
    return new FakeRingClient();
  }
  // Loaded only here, so tests and the fake never touch the native module.
  const { createNativeRingClient } = require('../ring/native') as typeof import('../ring/native');
  return createNativeRingClient();
}

export default function RootLayout() {
  const [client] = useState(createClient);
  return <RingLayout client={client} />;
}
