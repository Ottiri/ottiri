// The controller of Agent access: one rights change at a time for one agent
// Terminal, sent once.
//
// An enabling change (isEnabling: Control on, a Link, Answer prompts on, a grant) first shows
// a confirmation sheet that names it, then asks for a fresh confirmation (confirmFresh) titled
// with that exact change. One confirmation sends one change: the change is frozen when the
// sheet opens, with what it was confirmed against (the Host's session and rights revision,
// RightsBasis); the core checks all of it again under its locks, when it queues the frame and
// when its writer starts it (crates/ffi/src/rights.rs). The sheet, its OK handler and the
// prompt belong to one flight (its token) with its frozen change and texts: an OK from a sheet
// that was closed or replaced does nothing, and an enabling change without its texts is never
// sent. Only after the confirmation does the app mint the core's token for that exact change
// (beginRightsChange), which the one write consumes. Turning off, removing and Decline need
// only the unlocked app.
//
// Whatever ends a confirmation (OpFence): the App lock, the app going to the background
// (during the prompt or after it, confirmationStands), leaving the screen, a new session to
// the Host, a list that changes rights or Terminals, or a new displayed name of the holder or
// the target, while the sheet or the prompt is up.
// The sheet then closes, nothing is sent, and an op not yet written is withdrawn
// (cancelRightsChange; the core also withdraws on background). The confirmation is app-side
// only: the Host trusts this phone's session, not the biometric; the core's fence and
// token are not proof of a biometric check.
//
// After a change is sent the screen waits until a list shows it (changeShown); the Host
// sends that list before its answer. Sent with no answer (Indeterminate): the same wait.
// The wait has a fixed deadline (ACCESS_SETTLE_MS from the send, never restarted by a list);
// after it the wait ends and the screen says the outcome is not confirmed: the person reviews
// the current list, and any retry is a new change with a new confirmation.
import { useFocusEffect } from 'expo-router';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AppState, Platform } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type Host, type RightsBasis, type RightsChange, type RingFailure, type Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { authInProgress, confirmFresh } from '../security/biometric';
import { strings } from '../strings';
import { accessAvailability, changeError, changeShown, describeChange, isEnabling, targetOf, type ChangeNames, type ChangeText } from './access';
import { terminalName } from './terminalName';
import { confirmationStands } from './startupParameters';
import { OpFence, type OpKey } from './terminalActionRules';

/** A sent change waits this long (from the send, fixed) for a list that shows it; then it is not confirmed. */
export const ACCESS_SETTLE_MS = 5000;

export type AccessPhase = 'idle' | 'sheet' | 'confirming' | 'sending';

export interface AccessSheet {
  /** The flight this sheet belongs to: its OK handler acts only for it. */
  token: number;
  change: RightsChange;
  text: ChangeText;
}

export interface AccessController {
  phase: AccessPhase;
  /** The confirmation sheet of the enabling change waiting for the owner. */
  sheet: AccessSheet | null;
  /** A sent change waits for a list that shows it. */
  pending: RightsChange | null;
  /** What the last change came to, when it failed. */
  error: string | null;
  /**
   * Starts a change of `holder`'s rights (default: this screen's Terminal; another one for an
   * inbound Link, which is the holder's): a sheet for an enabling one, sent at once otherwise.
   */
  start(change: RightsChange, names: ChangeNames, holder?: string): void;
  /** The OK of the sheet of flight `token`: the fresh confirmation, then the one change. */
  confirm(token: number): void;
  /** The sheet's Cancel (or its dismissal): nothing is sent. */
  cancel(): void;
  clearError(): void;
}

function failureOf(e: unknown): RingFailure {
  return e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };
}

function holderOf(h: Host | undefined, id: string): Terminal | undefined {
  return h?.terminals.find((x) => x.id === id);
}

function basisOf(host: Host | undefined): RightsBasis {
  return { sessionEpoch: host?.sessionEpoch ?? 0, rightsRevision: host?.rightsRevision ?? 0 };
}

/** The displayed names of a change's holder and target, as the sheet and the prompt name them. */
function namesKey(host: Host | undefined, holder: string, change: RightsChange): string {
  const name = (id: string | undefined) => {
    const x = id === undefined ? undefined : holderOf(host, id);
    return x ? terminalName(x) : '';
  };
  return JSON.stringify([name(holder), name(targetOf(change))]);
}

export function useAccessChange(hostKey: string, holderId: string): AccessController {
  const { client, snapshot } = useRing();
  const { locked, isLocked } = useAppLock();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const t = host?.terminals.find((x) => x.id === holderId);
  const latest = useRef<{ host: Host | undefined; t: Terminal | undefined }>({ host, t });
  latest.current = { host, t };

  const fenceRef = useRef<OpFence | null>(null);
  if (!fenceRef.current) {
    fenceRef.current = new OpFence();
  }
  const fence = fenceRef.current;

  const [phase, setPhase] = useState<AccessPhase>('idle');
  const [sheet, setSheet] = useState<AccessSheet | null>(null);
  const [pending, setPending] = useState<{ change: RightsChange; holder: string; deadline: number } | null>(null);
  const [error, setError] = useState<string | null>(null);

  // The operation in flight: its token, key, frozen basis, and its core op once begun.
  // `asked`: its confirmation was asked for (set at once: a second tap on OK finds it).
  // `text`: the frozen texts of the sheet and the prompt; `names`: the displayed names they show.
  const flight = useRef<{
    token: number;
    key: OpKey;
    basis: RightsBasis;
    change: RightsChange;
    text: ChangeText | null;
    names: string;
    op: number | null;
    asked: boolean;
  } | null>(null);
  const aborts = useRef(new Set<AbortController>());

  const keyNow = useCallback(
    (holder: string): OpKey => ({ hostKey, terminalId: holder, epoch: latest.current.host?.sessionEpoch }),
    [hostKey],
  );

  type Flight = NonNullable<typeof flight.current>;
  /** Flight `f` is over (a later one is left alone). */
  const finish = useCallback(
    (f: Flight) => {
      fence.finish(f.token);
      if (flight.current === f) {
        flight.current = null;
        setSheet(null);
        setPhase('idle');
      }
    },
    [fence],
  );

  /** Ends a confirmation: nothing more is sent for it, an unwritten op is withdrawn. */
  const invalidate = useCallback(() => {
    fence.invalidate();
    aborts.current.forEach((a) => a.abort());
    const f = flight.current;
    if (f?.op !== null && f?.op !== undefined) {
      client.cancelRightsChange(f.op);
    }
    // A sheet not yet confirmed simply closes (a prompt in progress ends with it).
    if (f && f.op === null) {
      finish(f);
    }
  }, [fence, client, finish]);

  // Leaving the screen (or unmounting) ends it.
  useFocusEffect(useCallback(() => () => invalidate(), [invalidate]));
  useEffect(() => () => invalidate(), [invalidate]);
  // The background ends it; not `inactive` (Face ID's own prompt), not while the prompt is
  // up (Android's PIN screen): that is checked once it settles (confirmationStands).
  useEffect(() => {
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'background' && !authInProgress()) {
        invalidate();
      }
    });
    return () => sub.remove();
  }, [invalidate]);
  // The App lock ends it.
  useEffect(() => {
    if (locked) {
      invalidate();
    }
  }, [locked, invalidate]);
  // A new session, or a list that moved what the change was confirmed against, ends a sheet or
  // a prompt. Not once sent: the Host's own list arrives before its answer.
  useEffect(() => {
    const f = flight.current;
    if (!f || f.op !== null) {
      return;
    }
    if (
      host?.sessionEpoch !== f.basis.sessionEpoch ||
      (host?.rightsRevision ?? 0) !== f.basis.rightsRevision ||
      accessAvailability(host, holderOf(host, f.key.terminalId)) !== 'enabled' ||
      namesKey(host, f.key.terminalId, f.change) !== f.names
    ) {
      invalidate();
    }
  }, [host, invalidate]);

  // The pending state ends once a list shows the change, or at its fixed deadline: then the
  // outcome is not confirmed and the screen shows the current list to review.
  const pendingHolder = pending ? holderOf(host, pending.holder) : undefined;
  const shown = pending && host ? changeShown(pending.change, pendingHolder?.rights, host) : false;
  const gone = !!pending && !pendingHolder;
  useEffect(() => {
    if (pending && (shown || gone)) {
      setPending(null);
    }
  }, [pending, shown, gone]);
  useEffect(() => {
    if (!pending) {
      return undefined;
    }
    const timer = setTimeout(
      () => {
        setPending((cur) => {
          if (cur !== pending) {
            return cur;
          }
          setError(strings.access.err.notConfirmed);
          return null;
        });
      },
      Math.max(0, pending.deadline - Date.now()),
    );
    return () => clearTimeout(timer);
  }, [pending]);

  /** Sends the frozen change of flight `f` once (its op begun now, after any confirmation). */
  const send = useCallback(
    async (f: Flight) => {
      if (!fence.valid(f.token, f.key) || isLocked()) {
        return;
      }
      setPhase('sending');
      // The core's token for this exact change, minted now that it is confirmed; registered
      // before the call: a withdrawal is kept until it is used.
      const op = client.beginRightsChange(f.key.hostKey, f.key.terminalId, f.change);
      f.op = op;
      const wait = () => setPending({ change: f.change, holder: f.key.terminalId, deadline: Date.now() + ACCESS_SETTLE_MS });
      try {
        const rights = await client.changeRights(f.key.hostKey, f.key.terminalId, f.change, f.basis, op);
        const h = latest.current.host;
        const listed = holderOf(h, f.key.terminalId)?.rights;
        if (!(h && changeShown(f.change, rights, h) && changeShown(f.change, listed, h))) {
          wait();
        }
      } catch (e) {
        const fl = failureOf(e);
        const msg = changeError(fl);
        if (msg === null) {
          // Indeterminate: it may have happened; the next list says, until the deadline.
          wait();
        } else if (!(fl.kind === 'stale' && fl.reason === 'cancelled')) {
          setError(msg);
        }
      }
    },
    [client, fence, isLocked],
  );

  const start = useCallback(
    (change: RightsChange, names: ChangeNames, holder: string = holderId) => {
      const now = latest.current;
      if (isLocked()) {
        setError(strings.access.unavailable.locked);
        return;
      }
      if (accessAvailability(now.host, holderOf(now.host, holder)) !== 'enabled' || pending) {
        return;
      }
      const key = keyNow(holder);
      // Reserved before anything is awaited: a second tap finds it taken.
      const token = fence.reserve(key);
      if (token === null) {
        return;
      }
      const text = describeChange(change, names);
      const f: Flight = {
        token,
        key,
        basis: basisOf(now.host),
        change,
        text,
        names: namesKey(now.host, holder, change),
        op: null,
        asked: false,
      };
      flight.current = f;
      setError(null);
      if (!isEnabling(change)) {
        void send(f).finally(() => finish(f));
        return;
      }
      if (!text) {
        // Never sent without the confirmation that names it.
        fence.invalidate();
        finish(f);
        setError(strings.access.err.notConfirmed);
        return;
      }
      setSheet({ token, change, text });
      setPhase('sheet');
    },
    [fence, finish, isLocked, keyNow, pending, send, holderId],
  );

  const confirm = useCallback((token: number) => {
    const f = flight.current;
    // Only the sheet of the flight in progress: a handler of a closed or replaced sheet does
    // nothing. The prompt names the flight's own frozen change.
    const text = f?.text;
    if (!f || f.token !== token || !text || f.asked || isLocked() || !fence.valid(f.token, f.key)) {
      return;
    }
    // One confirmation for this change, asked once.
    f.asked = true;
    setPhase('confirming');
    // What the app's lifecycle did during this prompt and after it (confirmationStands).
    const during: string[] = [];
    const after: string[] = [];
    let prompting = true;
    const lifecycle = AppState.addEventListener('change', (st) => (prompting ? during : after).push(st));
    void (async () => {
      try {
        const abort = new AbortController();
        aborts.current.add(abort);
        let c;
        try {
          // Fresh for this change, titled with it: nothing is cached or reused.
          c = await confirmFresh(text.biometric, abort.signal);
        } finally {
          aborts.current.delete(abort);
          prompting = false;
        }
        if (c !== 'confirmed') {
          if (c === 'no-credential') {
            // Verifiably no biometric and no screen lock: the setup advice.
            setError(strings.access.confirmNoCredential);
          } else if (c === 'unavailable') {
            setError(strings.access.confirmUnavailable);
          } else if (c === 'failed') {
            setError(strings.access.confirmFailed);
          }
          return;
        }
        // Valid only for this prompt: a real departure (or an ambiguous one) voids it.
        if (!confirmationStands(Platform.OS, during, after, AppState.currentState)) {
          fence.invalidate();
          return;
        }
        const now = latest.current;
        if (
          !fence.valid(f.token, f.key) ||
          isLocked() ||
          accessAvailability(now.host, holderOf(now.host, f.key.terminalId)) !== 'enabled' ||
          now.host?.sessionEpoch !== f.basis.sessionEpoch ||
          (now.host?.rightsRevision ?? 0) !== f.basis.rightsRevision ||
          namesKey(now.host, f.key.terminalId, f.change) !== f.names
        ) {
          return;
        }
        await send(f);
      } finally {
        lifecycle.remove();
        finish(f);
      }
    })();
  }, [fence, isLocked, send, finish]);

  const cancel = useCallback(() => {
    const f = flight.current;
    if (f && f.op === null && !f.asked) {
      fence.invalidate();
      finish(f);
    }
  }, [fence, finish]);

  const clearError = useCallback(() => setError(null), []);

  return {
    phase,
    sheet,
    pending: pending?.change ?? null,
    error,
    start,
    confirm,
    cancel,
    clearError,
  };
}
