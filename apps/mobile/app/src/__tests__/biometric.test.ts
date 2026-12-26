import * as LocalAuthentication from 'expo-local-authentication';
import { AUTH_HOLD_MAX_MS, authInProgress, confirmFresh, onAuthSettled } from '../security/biometric';
import { strings } from '../strings';

jest.mock('expo-local-authentication', () => ({
  SecurityLevel: { NONE: 0, SECRET: 1, BIOMETRIC_WEAK: 2, BIOMETRIC_STRONG: 3 },
  hasHardwareAsync: jest.fn(),
  getEnrolledLevelAsync: jest.fn(),
  authenticateAsync: jest.fn(),
}));

const la = LocalAuthentication as jest.Mocked<typeof LocalAuthentication>;

beforeEach(() => {
  jest.clearAllMocks();
  la.getEnrolledLevelAsync.mockResolvedValue(3);
  la.authenticateAsync.mockResolvedValue({ success: true });
});

describe('confirmFresh', () => {
  it('confirmed, with the device credential allowed and strong biometrics', async () => {
    await expect(confirmFresh(strings.biometric.promptOn)).resolves.toBe('confirmed');
    expect(la.authenticateAsync).toHaveBeenCalledWith({
      promptMessage: strings.biometric.promptOn,
      cancelLabel: strings.biometric.cancel,
      disableDeviceFallback: false,
      biometricsSecurityLevel: 'strong',
    });
  });

  it('a PIN alone is enough (no biometric enrolled)', async () => {
    la.getEnrolledLevelAsync.mockResolvedValue(1);
    await expect(confirmFresh('x')).resolves.toBe('confirmed');
  });

  it('cancelling is cancelled', async () => {
    for (const error of ['user_cancel', 'system_cancel', 'app_cancel'] as const) {
      la.authenticateAsync.mockResolvedValueOnce({ success: false, error });
      await expect(confirmFresh('x')).resolves.toBe('cancelled');
    }
  });

  it('no biometric and no screen lock is no-credential, without a prompt; an error code only unavailable', async () => {
    la.getEnrolledLevelAsync.mockResolvedValue(0);
    await expect(confirmFresh('x')).resolves.toBe('no-credential');
    expect(la.authenticateAsync).not.toHaveBeenCalled();
    la.getEnrolledLevelAsync.mockResolvedValue(1);
    la.authenticateAsync.mockResolvedValueOnce({ success: false, error: 'passcode_not_set' });
    await expect(confirmFresh('x')).resolves.toBe('unavailable');
  });

  it('not recognised, locked out or an error is failed', async () => {
    la.authenticateAsync.mockResolvedValueOnce({ success: false, error: 'lockout' });
    await expect(confirmFresh('x')).resolves.toBe('failed');
    la.authenticateAsync.mockResolvedValueOnce({ success: false, error: 'authentication_failed' });
    await expect(confirmFresh('x')).resolves.toBe('failed');
    la.authenticateAsync.mockRejectedValueOnce(new Error('boom'));
    await expect(confirmFresh('x')).resolves.toBe('failed');
  });

  it('is fresh every time: two calls prompt twice', async () => {
    await confirmFresh('x');
    await confirmFresh('x');
    expect(la.authenticateAsync).toHaveBeenCalledTimes(2);
  });

  it('says while a confirmation is in flight, and when it settles', async () => {
    let resolve: (r: LocalAuthentication.LocalAuthenticationResult) => void = () => {};
    la.authenticateAsync.mockImplementationOnce(() => new Promise((r) => (resolve = r)) as never);
    const settled = jest.fn();
    const off = onAuthSettled(settled);
    expect(authInProgress()).toBe(false);
    const p = confirmFresh('x');
    expect(authInProgress()).toBe(true);
    await Promise.resolve();
    await Promise.resolve();
    expect(la.authenticateAsync).toHaveBeenCalled();
    resolve({ success: true });
    await expect(p).resolves.toBe('confirmed');
    expect(authInProgress()).toBe(false);
    expect(settled).toHaveBeenCalledTimes(1);
    off();
  });

  it('each call holds for a bounded time of its own; a late answer is ignored', async () => {
    jest.useFakeTimers();
    try {
      la.authenticateAsync.mockImplementation(() => new Promise(() => {}) as never);
      const a = confirmFresh('a');
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS / 2);
      const b = confirmFresh('b');
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS / 2);
      await expect(a).resolves.toBe('expired');
      // B has its own deadline: A's expiry does not end it, and B does not extend A.
      expect(authInProgress()).toBe(true);
      jest.advanceTimersByTime(AUTH_HOLD_MAX_MS / 2);
      await expect(b).resolves.toBe('expired');
      expect(authInProgress()).toBe(false);
    } finally {
      jest.useRealTimers();
    }
  });

  it('an aborted call ends its hold at once', async () => {
    la.authenticateAsync.mockImplementation(() => new Promise(() => {}) as never);
    const ctl = new AbortController();
    const p = confirmFresh('x', ctl.signal);
    expect(authInProgress()).toBe(true);
    ctl.abort();
    await expect(p).resolves.toBe('cancelled');
    expect(authInProgress()).toBe(false);
  });
});

describe('the absolute deadline', () => {
  it('a success that arrives past the deadline is expired, never confirmed (timers did not run)', async () => {
    let resolve: (r: LocalAuthentication.LocalAuthenticationResult) => void = () => {};
    la.authenticateAsync.mockImplementationOnce(() => new Promise((r) => (resolve = r)) as never);
    const now = jest.spyOn(Date, 'now');
    const t0 = Date.now();
    now.mockReturnValue(t0);
    const p = confirmFresh('x');
    await Promise.resolve();
    await Promise.resolve();
    now.mockReturnValue(t0 + AUTH_HOLD_MAX_MS + 1);
    resolve({ success: true });
    await expect(p).resolves.toBe('expired');
    expect(authInProgress()).toBe(false);
    now.mockRestore();
  });

  it('a wall clock moved backwards counts as past the deadline', async () => {
    const now = jest.spyOn(Date, 'now');
    const t0 = Date.now();
    now.mockReturnValueOnce(t0).mockReturnValue(t0 - 1000);
    await expect(confirmFresh('x')).resolves.toBe('expired');
    now.mockRestore();
  });
});

