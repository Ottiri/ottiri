import { requireOptionalNativeModule, type EventSubscription } from 'expo-modules-core';

/** The OS notification permission. */
export type PushPermission = 'granted' | 'denied' | 'undetermined';

/** This phone's push token: FCM on Android, APNs on iOS (hex). */
export interface PushToken {
  platform: 'android' | 'ios';
  token: string;
  /** iOS only: the APNs environment the token belongs to. */
  apnsEnv?: 'production' | 'development';
}

/**
 * Push for JavaScript. Decrypting a push is not here: the Android push service and
 * the iOS Notification Service Extension open it in Rust. JavaScript only gets the permission
 * and the token, registers with the Push Gateway (src/push) and routes taps.
 */
export interface OttiriPushModule {
  /** The push directory the opener shares (App Group container on iOS, no_backup on Android). */
  pushDir(): string;
  permission(): Promise<PushPermission>;
  /** Asks the OS once; afterwards only the phone's settings can turn it on. */
  requestPermission(): Promise<PushPermission>;
  /** `null`: no push service (no Firebase project in this build, or no APNs token yet). */
  getToken(): Promise<PushToken | null>;
  /** FCM deleteToken / iOS unregisterForRemoteNotifications (Forget). */
  deleteToken(): Promise<void>;
  /** Whether the token changed since the last call (FCM rotated it while the app was closed). */
  takeTokenChanged(): boolean;
  /** The opaque handle of a notification tap that has not been taken yet. */
  takeTap(): string | null;
  /**
   * Of the notifications of `thread` (a Host), only the one that tells one of `notices` stays:
   * the others were seen, or are over. One that tells no notice stays too.
   */
  keepNotices(thread: string, notices: string[]): void;
  /** Removes this app's delivered notifications and any queued tap. */
  clearDelivered(): void;
  /** Opens the phone's notification settings for this app. */
  openSettings(): void;
  addListener(event: 'onTap', cb: (e: { handle: string }) => void): EventSubscription;
  addListener(event: 'onToken', cb: () => void): EventSubscription;
}

/** `null` where the native module is not built in (Expo Go, tests). */
export const OttiriPush = requireOptionalNativeModule<OttiriPushModule>('OttiriPush');

export default OttiriPush;
