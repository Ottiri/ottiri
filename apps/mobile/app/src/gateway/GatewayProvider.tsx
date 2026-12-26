// The gateway controller for the screens. It tells the Rust core the gateway's keys and the
// Hosted Relay's URL once, and runs the controller on every snapshot while the app is in the
// foreground, and when a Hosted hold begins without one (the Ring's pass expired). Outside the
// App lock: a registration signs one request for the Push Gateway and puts the Ring's pass on
// the Relay. The push sync registers through this controller too (`registerDevice`, see
// PushProvider).
import { createContext, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { AppState, Platform } from 'react-native';
import { useRing } from '../ring/context';
import { gatewayConfig, type GatewayConfig } from './config';
import { GatewayController, type GatewayState } from './controller';
import { GatewayClient, type FetchLike } from './gateway';
import { useHostedHold } from '../ui/useHostedHold';

export interface GatewayContextValue {
  controller: GatewayController;
  state: GatewayState;
}

const GatewayContext = createContext<GatewayContextValue | null>(null);

export interface GatewayProviderProps {
  children: ReactNode;
  /** Tests: these instead of the configured ones. */
  fetchImpl?: FetchLike;
  config?: GatewayConfig;
}

export function GatewayProvider({ children, fetchImpl, config }: GatewayProviderProps) {
  const { client, snapshot } = useRing();
  const platform: 'ios' | 'android' = Platform.OS === 'ios' ? 'ios' : 'android';
  // One configuration and one controller per client.
  const cfg = useMemo(() => config ?? gatewayConfig(), [client]); // eslint-disable-line react-hooks/exhaustive-deps
  const [controller, setController] = useState<GatewayController | null>(null);
  const [state, setState] = useState<GatewayState | null>(null);

  useEffect(() => {
    // Before the Ring connects (this effect runs before the RingProvider's own).
    try {
      client.setGatewayKeys(cfg.gatewayKeys);
    } catch {
      // A malformed key in the configuration: tokens show as unverified.
    }
    if (cfg.hostedRelayUrl) {
      client.setHostedRelayUrl(cfg.hostedRelayUrl);
    }
    const f = fetchImpl ?? (globalThis.fetch as unknown as FetchLike);
    const gateway = cfg.gatewayUrl ? new GatewayClient(f, cfg.gatewayUrl) : null;
    // Its own controller per mount: a re-mount never reuses a disposed one.
    const c = new GatewayController({
      gateway,
      ring: client,
      platform,
      active: () => AppState.currentState === 'active',
    });
    const off = c.subscribe(setState);
    setController(c);
    setState(c.getState());
    return () => {
      off();
      c.dispose();
    };
  }, [client, cfg]); // eslint-disable-line react-hooks/exhaustive-deps

  useEffect(() => {
    if (controller && AppState.currentState === 'active') {
      void controller.update(snapshot);
    }
  }, [controller, snapshot]);

  // A Hosted hold that began with no new snapshot (the Hosted token expired): refresh now.
  const hold = useHostedHold(snapshot);
  useEffect(() => {
    if (hold && controller && AppState.currentState === 'active') {
      void controller.update(client.snapshot());
    }
  }, [hold, controller, client]);

  useEffect(() => {
    if (!controller) {
      return;
    }
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'active') {
        void controller.foreground(client.snapshot());
      }
    });
    return () => sub.remove();
  }, [controller, client]);

  const value = useMemo(
    () => (controller && state ? { controller, state } : null),
    [controller, state],
  );
  return <GatewayContext.Provider value={value}>{children}</GatewayContext.Provider>;
}

/** The gateway controller; `null` outside a GatewayProvider. */
export function useGateway(): GatewayContextValue | null {
  return useContext(GatewayContext);
}
