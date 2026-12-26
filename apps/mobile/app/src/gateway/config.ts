// Where Ottiri's own servers are. A test build overrides them with EXPO_PUBLIC_*; a release
// build refuses to be made while an override is set (scripts/release-checks.js).
import { gatewayUrlAllowed } from './gateway';

/** The Push Gateway (`ACCESS_URL` in the protocol crate, services/push). */
export const GATEWAY_URL = 'https://push.ottiri.com';

/** Stands for a public key that is not made yet (a new gateway). */
export const GATEWAY_PUBLIC_KEY_PLACEHOLDER = 'SET-THE-PUSH-GATEWAY-PUBLIC-KEY';
/**
 * The Push Gateway's public key: b64u `x` (43 characters) of its `/v1/keys` (kid `FUGK-Z55CE8`). The one place to
 * set it. No release build is made while it is the placeholder; the app then knows no key and
 * shows the Ring's pass as unverified.
 */
export const GATEWAY_PUBLIC_KEY: string = 'tX_QNJCLijX-GgmZDh6vPws33JOF1-jBrHiu_lVAEPE';
/** On a rotation the new key is added here first. */
export const GATEWAY_KEYS: string[] = GATEWAY_PUBLIC_KEY === GATEWAY_PUBLIC_KEY_PLACEHOLDER ? [] : [GATEWAY_PUBLIC_KEY];

/**
 * Whether the Push Gateway can send notifications to this system: it needs an APNs key for iOS,
 * and a Firebase project (also in the build) for Android. While it cannot, the app asks for no
 * permission, registers no address and says that there are no notifications yet.
 */
export const PUSH_OFFERED: Record<'ios' | 'android', boolean> = { ios: true, android: true };

/** Not published yet. */
export const PRIVACY_URL: string | null = null;

export interface GatewayConfig {
  /** `null`: the configured URL is not allowed (not https, not loopback http). */
  gatewayUrl: string | null;
  gatewayKeys: string[];
  /** Absent: the Rust core's default (ottiri-protocol's HOSTED_RELAY_URL). */
  hostedRelayUrl?: string;
}

export interface ConfigEnv {
  EXPO_PUBLIC_GATEWAY_URL?: string;
  EXPO_PUBLIC_GATEWAY_KEYS?: string;
  EXPO_PUBLIC_HOSTED_RELAY_URL?: string;
}

/** Expo inlines EXPO_PUBLIC_* only where they are read literally. */
function buildEnv(): ConfigEnv {
  return {
    EXPO_PUBLIC_GATEWAY_URL: process.env.EXPO_PUBLIC_GATEWAY_URL,
    EXPO_PUBLIC_GATEWAY_KEYS: process.env.EXPO_PUBLIC_GATEWAY_KEYS,
    EXPO_PUBLIC_HOSTED_RELAY_URL: process.env.EXPO_PUBLIC_HOSTED_RELAY_URL,
  };
}

export function gatewayConfig(env: ConfigEnv = buildEnv()): GatewayConfig {
  const url = env.EXPO_PUBLIC_GATEWAY_URL?.trim() || GATEWAY_URL;
  const keys = env.EXPO_PUBLIC_GATEWAY_KEYS?.trim();
  const hosted = env.EXPO_PUBLIC_HOSTED_RELAY_URL?.trim();
  return {
    gatewayUrl: gatewayUrlAllowed(url) ? url : null,
    gatewayKeys: keys
      ? keys
          .split(',')
          .map((k) => k.trim())
          .filter((k) => k.length > 0)
      : GATEWAY_KEYS,
    ...(hosted ? { hostedRelayUrl: hosted } : {}),
  };
}
