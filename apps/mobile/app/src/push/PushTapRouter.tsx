// Notification taps. Renders nothing. A tap carries only an opaque handle (Android
// intent extra, iOS userInfo); the Rust core resolves it from the opener's tap table, once,
// and only for the current enrollment. Then the Chat View (Agent access for an asks-access
// push, its status carried in the tap record) opens on top of the Inbox, under the
// App lock's cover when it is locked (nothing from a notification renders outside the Stack,
// and nothing is marked read under the cover).
import { usePathname, useRootNavigationState, useRouter } from 'expo-router';
import { useCallback, useEffect, useRef } from 'react';
import { OttiriPush, type OttiriPushModule } from '../../modules/ottiri-push/src';
import { useRing } from '../ring/context';
import { accessRoute, chatRoute } from '../ui/routes';
import { tapTarget } from './taps';

export function PushTapRouter({ native }: { native?: OttiriPushModule | null }) {
  const mod = native === undefined ? OttiriPush : native;
  const { client, status, snapshot } = useRing();
  const router = useRouter();
  const pathname = usePathname();
  const navReady = !!useRootNavigationState()?.key;
  const queued = useRef<string[]>([]);
  const paired = status.kind === 'paired';
  // Past the index route's own redirect: a cold start's first screen is in place.
  const settled = navReady && pathname !== '/';

  const pathRef = useRef(pathname);
  pathRef.current = pathname;
  const statusRef = useRef(status);
  statusRef.current = status;
  const snapRef = useRef(snapshot);
  snapRef.current = snapshot;

  const drain = useCallback(() => {
    if (!mod || statusRef.current.kind !== 'paired') {
      return;
    }
    const cold = mod.takeTap();
    if (cold) {
      queued.current.push(cold);
    }
    const handles = queued.current.splice(0);
    for (const h of handles) {
      let tap;
      try {
        tap = client.takePushTap(h);
      } catch {
        tap = undefined;
      }
      const t = tapTarget(tap, statusRef.current, snapRef.current);
      if (!t) {
        continue;
      }
      // On the Inbox already (a cold start): only the Chat View goes on top. Two navigations
      // in one frame of a starting app is what native-stack mounts badly.
      if (pathRef.current !== '/inbox') {
        router.dismissTo('/inbox');
      }
      if (t.kind === 'chat') {
        router.push(chatRoute(t.hostKey, t.terminalId));
      } else if (t.kind === 'access') {
        router.push(accessRoute(t.hostKey, t.terminalId));
      }
    }
  }, [mod, client, router]);

  useEffect(() => {
    if (!mod?.addListener) {
      return;
    }
    const sub = mod.addListener('onTap', (e) => {
      if (typeof e?.handle === 'string') {
        queued.current.push(e.handle);
        if (settled && statusRef.current.kind === 'paired') {
          drain();
        }
      }
    });
    return () => sub.remove();
  }, [mod, settled, drain]);

  // A cold start's tap, once paired and the first screen is in place (after that screen's
  // first frame).
  useEffect(() => {
    if (!paired || !settled) {
      return;
    }
    const t = setTimeout(drain, 0);
    return () => clearTimeout(t);
  }, [paired, settled, drain]);

  // Forget: a queued tap belongs to the Ring that is gone.
  useEffect(() => {
    if (!paired) {
      queued.current = [];
    }
  }, [paired]);

  return null;
}
