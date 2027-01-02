import { Slot } from 'expo-router';
import { act, fireEvent, renderRouter, screen } from 'expo-router/testing-library';
import Settings from '../app/notifications';
import { PushProvider } from '../push/PushProvider';
import { RingClientOverride, RingProvider } from '../ring/context';
import { FakeRingClient, fakeSummary } from '../ring/fake';
import type { Host, RingClient, Snapshot } from '../ring/types';
import { notificationRowText } from '../screens/Settings';
import { lockGuardedClient } from '../security/lockedClient';
import { strings } from '../strings';
import { host, snap } from '../../test/fixtures';
import type { OttiriPushModule } from '../../modules/ottiri-push/src';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  hasHardwareAsync: jest.fn(),
  getEnrolledLevelAsync: jest.fn(async () => 1),
  authenticateAsync: jest.fn(),
}));

const n = strings.settings.notifications;

function nativePush(over: Partial<OttiriPushModule> = {}): OttiriPushModule {
  return {
    pushDir: () => '/push',
    permission: jest.fn(async () => 'granted' as const),
    requestPermission: jest.fn(async () => 'granted' as const),
    getToken: jest.fn(async () => ({ platform: 'android' as const, token: 'tok' })),
    deleteToken: jest.fn(async () => undefined),
    takeTokenChanged: () => false,
    takeTap: () => null,
    keepNotices: jest.fn(),
    clearDelivered: jest.fn(),
    openSettings: jest.fn(),
    addListener: jest.fn(() => ({ remove() {} })) as never,
    ...over,
  };
}

async function flush() {
  await act(async () => {
    for (let i = 0; i < 10; i += 1) {
      await Promise.resolve();
    }
  });
}

function render(
  opts: { native?: OttiriPushModule; hosts?: Host[]; locked?: boolean; registered?: boolean; offered?: boolean; snapshot?: Partial<Snapshot> } = {},
) {
  const fake = new FakeRingClient();
  fake.deviceStatus = { kind: 'paired', ring: fakeSummary, protection: 'tee' };
  fake.emit(snap(opts.hosts ?? [], opts.snapshot));
  const native = opts.native ?? nativePush();
  const screens: RingClient = opts.locked ? lockGuardedClient(fake, () => true) : fake;
  renderRouter(
    {
      _layout: () => (
        <RingProvider client={fake}>
          <PushProvider
            offered={opts.offered ?? true}
            native={native}
            register={async () =>
              opts.registered
                ? { kind: 'ok', ringId: fakeSummary.ringId, signKey: 'me-key', blob: 'opb1.b', blobExpiresAtS: 4_000_000_000 }
                : { kind: 'needs-access' }
            }
          >
            <RingClientOverride client={screens}>
              <Slot />
            </RingClientOverride>
          </PushProvider>
        </RingProvider>
      ),
      settings: Settings,
    },
    { initialUrl: '/settings' },
  );
  return { fake, native };
}

describe('Settings → Notifications', () => {
  it('the switches store the triggers; a failed save says so and keeps the switch', async () => {
    const { fake } = render();
    await flush();
    expect(screen.getByText(n.heading)).toBeTruthy();
    expect(screen.getByTestId('push-needs-you').props.value).toBe(true);
    await act(async () => {
      fireEvent(screen.getByTestId('push-finished'), 'valueChange', false);
    });
    await flush();
    expect(fake.calls).toContain('setPushTriggers:true:false:true');
    expect(screen.getByTestId('push-finished').props.value).toBe(false);
    expect(screen.queryByTestId('push-save-failed')).toBeNull();
    fake.failPushTriggers = { kind: 'internal', message: 'disk' };
    await act(async () => {
      fireEvent(screen.getByTestId('push-needs-you'), 'valueChange', false);
    });
    await flush();
    expect(screen.getByTestId('push-save-failed').props.children).toBe(n.saveFailed);
    expect(screen.getByTestId('push-needs-you').props.value).toBe(true);
    expect(screen.getByText('Notifications aren’t sent while any phone in your Ring is connected and showing Ottiri.')).toBeTruthy();
    expect(screen.getByText(n.lockScreen)).toBeTruthy();
  });

  it('access requests have their own switch, on by default; alone it keeps push on', async () => {
    const { fake } = render();
    await flush();
    const sw = screen.getByTestId('push-asks-access');
    expect(sw.props.value).toBe(true);
    expect(screen.getByText(n.asksAccess.hint)).toBeTruthy();
    for (const id of ['push-needs-you', 'push-finished']) {
      await act(async () => {
        fireEvent(screen.getByTestId(id), 'valueChange', false);
      });
      await flush();
    }
    expect(fake.calls).toContain('setPushTriggers:false:false:true');
    expect(fake.pushState().triggers).toEqual({ needsYou: false, finished: false, asksAccess: true });
    await act(async () => {
      fireEvent(screen.getByTestId('push-asks-access'), 'valueChange', false);
    });
    await flush();
    expect(fake.calls).toContain('setPushTriggers:false:false:false');
    expect(screen.getByTestId('push-asks-access').props.value).toBe(false);
  });

  it('the words of agents have their own switch, on by default', async () => {
    const { fake } = render();
    await flush();
    expect(screen.getByTestId('push-agent-words').props.value).toBe(true);
    await act(async () => {
      fireEvent(screen.getByTestId('push-agent-words'), 'valueChange', false);
    });
    await flush();
    expect(fake.calls).toContain('setAgentWords:false');
    expect(screen.getByTestId('push-agent-words').props.value).toBe(false);
  });

  it('permission never asked: Allow asks the OS', async () => {
    const native = nativePush({ permission: jest.fn(async () => 'undetermined' as const) });
    render({ native });
    await flush();
    await act(async () => {
      fireEvent.press(screen.getByTestId('push-allow'));
    });
    await flush();
    expect(native.requestPermission).toHaveBeenCalledTimes(1);
  });

  it('permission off: the status says so and Open settings goes to the phone settings', async () => {
    const native = nativePush({ permission: jest.fn(async () => 'denied' as const) });
    render({ native });
    await flush();
    expect(screen.getByTestId('push-status').props.children).toBe(n.permissionOff);
    expect(screen.queryByTestId('push-allow')).toBeNull();
    fireEvent.press(screen.getByTestId('push-open-settings'));
    expect(native.openSettings).toHaveBeenCalledTimes(1);
  });

  it('while Ottiri cannot send any: says so, with nothing to switch on, and asks the phone for nothing', async () => {
    const { native } = render({ offered: false });
    await flush();
    expect(screen.getByTestId('push-status').props.children).toBe(n.notYet);
    expect(screen.getByText(n.notYetHint)).toBeTruthy();
    expect(screen.queryByTestId('push-needs-you')).toBeNull();
    expect(screen.queryByTestId('push-allow')).toBeNull();
    expect(native.getToken).not.toHaveBeenCalled();
    expect(notificationRowText(null, snap([]), 1, false)).toBe(n.notYet);
  });

  it('without an entitlement of this phone: says that the Ring needs access', async () => {
    render();
    await flush();
    expect(screen.getByTestId('push-status').props.children).toBe(n.needsAccess);
    expect(n.needsAccess).toMatch(/on your computer.*Settings → Computers/);
  });

  it('registered, but the relay limits the Ring: it does not claim to work, it says Hosted is needed', async () => {
    render({ registered: true, snapshot: { link: { kind: 'connected', limited: true }, relayHosted: true } });
    await flush();
    await flush();
    expect(screen.getByTestId('push-status').props.children).toBe(n.relayLimited);
    expect(screen.queryByText(strings.settings.notificationsRegistered)).toBeNull();
  });

  it('the Settings row: "Registered" only when notifications can arrive', () => {
    const active = { permission: 'granted' as const, enrollment: 'active' as const, triggers: { needsYou: true, finished: true } };
    const t = strings.settings;
    expect(notificationRowText(active, snap([]), 1)).toBe(t.notificationsRegistered);
    expect(notificationRowText(active, snap([], { link: { kind: 'connected', limited: true }, relayHosted: true }), 1)).toBe(n.relayLimited);
    expect(notificationRowText({ ...active, enrollment: 'needs-access' }, snap([]), 1)).toBe(n.needsAccess);
    expect(notificationRowText({ ...active, enrollment: 'off' }, snap([]), 1)).toBe(t.notificationsNotRegistered);
    expect(notificationRowText(null, snap([]), 1)).toBe(t.notificationsUnknown);
  });

  it('registered and the Ring is not limited: nothing to say', async () => {
    render({ registered: true });
    await flush();
    await flush();
    expect(screen.queryByTestId('push-status')).toBeNull();
    expect(screen.queryByText(n.relayLimited)).toBeNull();
  });

  it('names the Hosts that send no notifications, and those that refused', async () => {
    render({
      hosts: [
        host('old', { kind: 'online' }, { kind: 'ready' }, [], { push: { kind: 'unsupported' } }),
        host('picky', { kind: 'online' }, { kind: 'ready' }, [], { push: { kind: 'failed', message: 'x' } }),
        host('fine', { kind: 'online' }, { kind: 'ready' }, [], { push: { kind: 'registered' } }),
      ],
    });
    await flush();
    expect(screen.getByTestId('push-host-unsupported-key-old').props.children).toBe(n.hostNoPush('old'));
    expect(screen.getByTestId('push-host-failed-key-picky').props.children).toBe(n.hostFailed('picky'));
    expect(screen.queryByTestId('push-host-unsupported-key-fine')).toBeNull();
    expect(screen.queryByTestId('push-host-failed-key-fine')).toBeNull();
  });

  it('a locked client refuses the change', async () => {
    const { fake } = render({ locked: true });
    await flush();
    await act(async () => {
      fireEvent(screen.getByTestId('push-finished'), 'valueChange', false);
    });
    await flush();
    expect(fake.calls.filter((c) => c.startsWith('setPushTriggers'))).toEqual([]);
    expect(screen.getByTestId('push-save-failed')).toBeTruthy();
    expect(screen.getByTestId('push-finished').props.value).toBe(true);
  });
});
