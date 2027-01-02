// The Terminal View's state: the live Terminal from the Rust core on one side, the xterm page
// in the WebView on the other (display only). Attached only while the screen has the focus.
// All input comes from the app's own controls: the compose field (`send`) and the key bar
// (`pressKey`).
import { useTerminalAction } from '../ui/useTerminalAction';
import { useAppearance } from '../theme/AppearanceProvider';
import { useFocusEffect } from 'expo-router';
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { WebViewMessageEvent } from 'react-native-webview';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import type { LiveEvent, LiveState, LiveTerminal, TypingState } from '../ring/types';
import { chunk, decodePageMsg, injection, type DisplayOptions, type HistoryAction, type HostMsg, type TerminalHistory } from './bridge';

const noHistory: TerminalHistory = { older: false, newer: false, alternate: false };
import { keySequence, type KeyName } from './keys';

export interface Size {
  cols: number;
  rows: number;
}

/** How long the "not connected" notice stays after a key that went nowhere. */
export const NOTICE_MS = 2000;

/** How long typing is kept while the connection is away (the core decides; `KEPT_MS` there). */
export const KEPT_MS = 5000;
/** The list of the computer comes a little after its Terminal. */
const SETTLE_MS = 1000;

/** What the WebView needs: its ref target. */
export interface PageRef {
  injectJavaScript(script: string): void;
}

export interface LiveView {
  state: LiveState;
  /** The size applied to the Terminal, once attached. */
  size: Size | null;
  /** What fits this phone at the base font (from the page). */
  fit: Size | null;
  /** The agent's exit code once it exited (typing is off). */
  exitCode: number | null;
  measuring: boolean;
  history: TerminalHistory;
  display(value: DisplayOptions): void;
  browse(action: HistoryAction): void;
  /** The connection is away for so short that the keyboard stays and typing is kept. */
  keeping: boolean;
  /** What became of typing that could not be sent at once. */
  typed: Exclude<TypingState, { kind: 'sent' }> | null;
  /** Something was sent while not attached. */
  notConnected: boolean;
  page: React.RefObject<PageRef | null>;
  /** Key the WebView itself so callbacks from a replaced document can be rejected. */
  pageKey: number;
  pageReady: boolean;
  onPageLoadStart(): void;
  onPageProcessLost(): void;
  onMessage(e: WebViewMessageEvent): void;
  pressKey(name: KeyName): boolean;
  /** Native keyboard only. The WebView never supplies input. */
  direct(data: string): boolean;
  inputEpoch: number;
  typing(active: boolean): void;
  /** Sends `text` and Enter (just Enter when empty); false when it did not go out. */
  send(text: string): boolean;
}

const same = (a: Size | null, b: Size | null) => !!a && !!b && a.cols === b.cols && a.rows === b.rows;

interface Attachment {
  handle: LiveTerminal | null;
  fitPhase: 'initial' | 'live' | 'blocked';
  pendingFit: Size | null;
  sentFit: Size | null;
  exited: boolean;
  /** Typing is kept now, or was until a moment ago. */
  keeping: boolean;
}

/**
 * Opens the live Terminal `id` of `hostKey` while focused and `enabled`; blur and unmount
 * close it (the computer detaches this phone). Events that reach the page before it is ready
 * wait, in order.
 */
export function useLiveTerminal(
  hostKey: string,
  id: string,
  enabled: boolean,
  onTap?: () => void,
  onArtifact?: (id: string, guess: boolean) => boolean,
): LiveView {
  const { client } = useRing();
  const action = useTerminalAction(hostKey, id);
  const { palette } = useAppearance();
  const { locked, isLocked: checkLock } = useAppLock();
  // Read the latest guard without reopening the stream on a provider render.
  const lockGuard = useRef(checkLock);
  useLayoutEffect(() => { lockGuard.current = checkLock; }, [checkLock]);
  const isLocked = useCallback(() => lockGuard.current(), []);
  const [state, setState] = useState<LiveState>({ kind: 'waiting' });
  const [size, setSize] = useState<Size | null>(null);
  const [fit, setFit] = useState<Size | null>(null);
  const [exitCode, setExitCode] = useState<number | null>(null);
  const [notConnected, setNotConnected] = useState(false);
  const [keeping, setKeeping] = useState(false);
  const [typed, setTyped] = useState<LiveView['typed']>(null);
  const keepTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const page = useRef<PageRef | null>(null);
  const [pageKey, setPageKey] = useState(0);
  const [pageReady, setPageReady] = useState(false);
  const document = useRef<{ key: number; started: boolean; ready: boolean; appCursor: boolean | null }>(
    { key: 0, started: false, ready: false, appCursor: false },
  );
  const pending = useRef<HostMsg[]>([]);
  const attachment = useRef<Attachment | null>(null);
  const [inputEpoch, setInputEpoch] = useState(0);
  const currentEpoch = useRef(0);
  const invalidateInput = useCallback(() => setInputEpoch(++currentEpoch.current), []);
  const typingActive = useRef(false);
  const typing = useCallback((active: boolean) => {
    if (document.current.key !== pageKey) return;
    typingActive.current = active;
    if (document.current.ready && page.current) {
      page.current.injectJavaScript(injection({ t: 'typing', active }));
    }
  }, [pageKey]);
  const replaceOnFocus = useRef(false);
  const noticeTimer = useRef<ReturnType<typeof setTimeout> | null>(null);

  const post = useCallback((m: HostMsg) => {
    if (document.current.ready && page.current) {
      page.current.injectJavaScript(injection(m));
    } else {
      pending.current.push(m);
    }
  }, []);

  const [history, setHistory] = useState(noHistory);
  const preference = useRef<DisplayOptions>({ fontSize: 13, fitWidth: false });
  const display = useCallback((value: DisplayOptions) => {
    preference.current = value;
    if (document.current.ready) post({ t: 'display', ...value });
  }, [post]);
  const browse = useCallback((action: HistoryAction) => {
    // Never queue a gesture for a replacement page or send it to the Host.
    if (document.current.key === pageKey && document.current.ready && page.current && attachment.current && !isLocked()) {
      post({ t: 'history', action });
    }
  }, [isLocked, pageKey, post]);

  const pageTheme = useCallback(() => post({ t: 'theme', background: palette.code, foreground: palette.text, cursor: palette.accentText }), [post, palette]);
  useEffect(() => { if (document.current.ready) pageTheme(); }, [pageTheme]);

  const clearFit = useCallback(() => {
    const a = attachment.current;
    if (a) {
      a.pendingFit = null;
      a.sentFit = null;
    }
    setFit(null);
  }, []);
  // Unlock does not re-send a measurement taken before or under the cover.
  const [measuring, setMeasuring] = useState(false);
  const nextRequest = useRef(0);
  const needsFit = useRef<number | undefined>(undefined);
  const requestFit = useCallback(() => {
    const request = ++nextRequest.current;
    needsFit.current = request;
    setMeasuring(true);
    if (document.current.ready && page.current && !isLocked()) post({ t: 'measure', request });
  }, [isLocked, post]);
  const wasLocked = useRef(locked);
  useLayoutEffect(() => {
    if (locked) clearFit();
    else if (wasLocked.current && attachment.current && attachment.current.fitPhase !== 'blocked') requestFit();
    wasLocked.current = locked;
  }, [locked, clearFit, requestFit]);

  const sendFit = useCallback((a: Attachment) => {
    if (attachment.current !== a || !document.current.ready || !page.current) return;
    if (isLocked()) {
      clearFit();
      return;
    }
    const proposed = a.pendingFit;
    if (a.fitPhase !== 'live' || !a.handle || !proposed) return;
    a.pendingFit = null;
    if (!same(a.sentFit, proposed)) {
      a.sentFit = proposed;
      // This is the last attachment state JS observed, not an on-wire lease.
      a.handle.resize(proposed.cols, proposed.rows);
    }
    if (needsFit.current) {
      needsFit.current = undefined;
      setMeasuring(false);
    }
  }, [clearFit, isLocked]);

  const keep = useCallback((a: Attachment, ms: number, then: () => void) => {
    a.keeping = true;
    setKeeping(true);
    if (keepTimer.current) clearTimeout(keepTimer.current);
    keepTimer.current = setTimeout(then, ms);
  }, []);
  const keepNoMore = useCallback((a: Attachment | null) => {
    if (keepTimer.current) clearTimeout(keepTimer.current);
    keepTimer.current = null;
    if (a) a.keeping = false;
    setKeeping(false);
  }, []);

  const open = useCallback(() => {
    // A fresh handle replays the screen: reset before its size and output.
    setExitCode(null);
    setState({ kind: 'waiting' });
    setSize(null);
    post({ t: 'reset' });
    const a: Attachment = { handle: null, fitPhase: 'initial', pendingFit: null, sentFit: null, exited: false, keeping: false };
    attachment.current = a;
    const h = client.openLive(hostKey, id, (e: LiveEvent) => {
      if (attachment.current !== a) return;
      switch (e.kind) {
        case 'state':
          if (e.state.kind === 'live') {
            // Reconnect or Relaunch can start running again. An attach to an exited
            // Terminal reports Exit after Live.
            if (a.exited) {
              a.exited = false;
              setExitCode(null);
            }
            // ResizeObserver won't fire again for a viewport that changed
            // while disconnected. Re-read the current page, not a saved fit.
            const recovered = a.fitPhase === 'blocked';
            a.fitPhase = 'live';
            if (a.keeping) keep(a, SETTLE_MS, () => keepNoMore(a));
            if (recovered) requestFit();
            else sendFit(a);
          } else if (e.state.kind === 'waiting' && a.fitPhase === 'live') {
            // Back in a moment, most of the time: the keyboard stays, and a new fit waits.
            a.fitPhase = 'initial';
            keep(a, KEPT_MS, () => {
              keepNoMore(a);
              invalidateInput();
              a.fitPhase = 'blocked';
              clearFit();
            });
          } else if (e.state.kind !== 'waiting' || a.fitPhase !== 'initial') {
            if (a.fitPhase === 'live' || a.keeping) invalidateInput();
            keepNoMore(a);
            a.fitPhase = 'blocked';
            clearFit();
          }
          setState(e.state);
          break;
        case 'size':
          setSize({ cols: e.cols, rows: e.rows });
          post({ t: 'size', cols: e.cols, rows: e.rows });
          break;
        case 'output':
          chunk(e.b64).forEach((b64) => post({ t: 'out', b64 }));
          break;
        case 'typing':
          setTyped(e.state.kind === 'sent' ? null : e.state);
          break;
        case 'exit':
          invalidateInput();
          keepNoMore(a);
          a.exited = true;
          a.fitPhase = 'blocked';
          clearFit();
          setExitCode(e.code);
          break;
      }
    });
    if (attachment.current === a) {
      a.handle = h;
      sendFit(a);
    } else {
      h.close();
    }
  }, [client, hostKey, id, post, clearFit, sendFit, requestFit, invalidateInput, keep, keepNoMore]);

  const detach = useCallback(() => {
    const a = attachment.current;
    attachment.current = null;
    typingActive.current = false;
    invalidateInput();
    needsFit.current = undefined;
    setMeasuring(false);
    pending.current = [];
    keepNoMore(a);
    setTyped(null);
    clearFit();
    a?.handle?.close();
  }, [clearFit, invalidateInput, keepNoMore]);

  const replacePage = useCallback(() => {
    const key = document.current.key + 1;
    document.current = { key, started: false, ready: false, appCursor: null };
    setHistory(noHistory);
    setPageReady(false);
    setPageKey(key);
  }, []);

  useFocusEffect(
    useCallback(() => {
      if (!enabled) return;
      if (replaceOnFocus.current) {
        // A new document measures even if the viewport is unchanged. An older page
        // only posts changes and cannot identify measurements from before this focus.
        replaceOnFocus.current = false;
        replacePage();
      }
      open();
      return () => {
        replaceOnFocus.current = true;
        detach();
      };
    }, [enabled, open, detach, replacePage]),
  );

  const onPageProcessLost = useCallback(() => {
    if (document.current.key !== pageKey || !page.current) return;
    // Invalidate the old page synchronously. A new keyed mount has its own ready and
    // fit messages; opening a new handle gets authoritative replay for that page.
    const wasOpen = attachment.current !== null;
    replacePage();
    detach();
    if (wasOpen) open();
  }, [pageKey, replacePage, detach, open]);

  const onPageLoadStart = useCallback(() => {
    const current = document.current;
    if (current.key !== pageKey || !page.current) return;
    // Native load events and page messages can be delivered on different paths.
    // The first load start belongs to the mount, even if ready arrived first.
    if (!current.started) {
      current.started = true;
      return;
    }
    onPageProcessLost();
  }, [pageKey, onPageProcessLost]);

  useEffect(
    () => () => {
      if (noticeTimer.current) {
        clearTimeout(noticeTimer.current);
      }
      if (keepTimer.current) clearTimeout(keepTimer.current);
    },
    [],
  );

  const input = useCallback((s: string): boolean => {
    // Nothing is typed under the App lock's cover (not even a handler that started before).
    const a = attachment.current;
    const observation = action() ?? (a?.keeping ? action('keeping') : a?.fitPhase === 'live' ? action('typing') : undefined);
    if (inputEpoch !== currentEpoch.current || needsFit.current || a?.exited || isLocked() || !observation) {
      return false;
    }
    const ok = !!a?.handle && a.handle.input(s, observation.handledCompletionId, observation.sessionEpoch);
    if (!ok) {
      setNotConnected(true);
      if (noticeTimer.current) {
        clearTimeout(noticeTimer.current);
      }
      noticeTimer.current = setTimeout(() => setNotConnected(false), NOTICE_MS);
    }
    else setTyped((now) => (now?.kind === 'lost' ? null : now));
    return ok;
  }, [isLocked, action, inputEpoch]);

  const direct = useCallback((data: string) => {
    const a = attachment.current;
    if (!document.current.ready || (a?.fitPhase !== 'live' && !a?.keeping)) return false;
    return input(data);
  }, [input]);

  const tap = useRef(onTap);
  tap.current = onTap;
  const openArtifact = useRef(onArtifact);
  openArtifact.current = onArtifact;

  const onMessage = useCallback(
    (e: WebViewMessageEvent) => {
      const current = document.current;
      if (current.key !== pageKey || !page.current) return;
      const m = decodePageMsg(e.nativeEvent.data);
      if (!m) return;
      if (m.t === 'ready') {
        if (current.ready) return;
        current.ready = true;
        setPageReady(true);
        pageTheme();
        const options = preference.current;
        if (options.fontSize !== 13 || options.fitWidth) post({ t: 'display', ...options });
        const waiting = pending.current;
        pending.current = [];
        waiting.forEach(post);
        if (typingActive.current) post({ t: 'typing', active: true });
        if (needsFit.current && !isLocked()) post({ t: 'measure', request: needsFit.current });
        return;
      }
      if (!current.ready) return;
      switch (m.t) {
        case 'history':
          setHistory({ older: m.older, newer: m.newer, alternate: m.alternate });
          break;
        case 'fit': {
          const a = attachment.current;
          if (!a || a.fitPhase === 'blocked') break;
          if (isLocked()) {
            clearFit();
            break;
          }
          // A queued observer event cannot satisfy a recovery request, nor
          // can a response to an earlier unlock or attachment. Once its answer is here and waits
          // for the connection, what the page says later is newer.
          const answered = m.request === undefined && a.pendingFit !== null;
          if (m.request !== needsFit.current && !answered) break;
          const measured = { cols: m.cols, rows: m.rows };
          setFit(measured);
          a.pendingFit = measured;
          sendFit(a);
          break;
        }
        case 'artifact':
          if (isLocked() || openArtifact.current?.(m.id, !!m.guess)) break;
          // Not of this session: a tap like any other.
          if (attachment.current) tap.current?.();
          break;
        case 'tap':
          if (attachment.current && !isLocked()) tap.current?.();
          break;
        case 'modes':
          current.appCursor = m.appCursor;
          break;
      }
    },
    [pageKey, post, pageTheme, isLocked, clearFit, sendFit],
  );

  const pressKey = useCallback((name: KeyName) => {
    const mode = document.current.appCursor;
    if (mode === null && (name === 'up' || name === 'down' || name === 'left' || name === 'right')) return false;
    return input(keySequence(name, mode ?? false));
  }, [input]);

  const send = useCallback((text: string) => input(`${text}\r`), [input]);

  return { state, size, fit, exitCode, measuring, history, display, browse, keeping, typed, notConnected, page, pageKey, pageReady, onPageLoadStart, onPageProcessLost, onMessage, pressKey, send, direct, inputEpoch, typing };
}
