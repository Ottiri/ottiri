import { ThemedSwitch, ThemedText as Text } from './ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
// The Terminal actions of an agent Terminal's screens (the Chat View; the Terminal View adds
// it the same way): a header button that opens a sheet with Rename and Use automatic name
// (RenameForm.tsx), Move to project (MoveForm.tsx), Role (RoleForm.tsx), the skip-permissions switch, Startup parameters
// (StartupParametersForm.tsx), Agent access (its own screen) and Close. Self-contained: `headerRight: () => <TerminalActions hostKey={…} terminalId={…} />`.
//
// Every skip-permissions change needs a fresh confirmation by the phone's owner
// (security/biometric.ts), fenced to this sheet, this Terminal and this session to its Host
// (OpFence): cancelling, dismissing the sheet, leaving the screen, the app going to the
// background or the session being replaced sends nothing. Applying Startup Parameters needs
// one too, fresh for every Apply; both Relaunches share one fence (one at a time). A
// confirmed Apply the app withdraws (the same events) is never sent if it has not gone out
// yet (the core's send deadline and `cancelStartupParameters`).
//
// Under the App lock (security/AppLockProvider.tsx) the sheet closes: its Modal is a window
// of its own, above the lock's cover. Close asks in the sheet (not in a system Alert, which
// would stay above the cover too).
import { useFocusEffect, useRouter } from 'expo-router';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AppState, Modal, Platform, Pressable, ScrollView, StyleSheet, View, useWindowDimensions } from 'react-native';
import { useRing } from '../ring/context';
import { RingError, type RingFailure, type Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { authInProgress, confirmFresh } from '../security/biometric';
import { strings } from '../strings';
import { accessMarkLabels, accessMarks, accessOffered } from './access';
import { agentName } from './inbox';
import { accessRoute, artifactsRoute } from './routes';
import { MoveForm } from './MoveForm';
import { RoleForm } from './RoleForm';
import { RenameForm, useRename } from './RenameForm';
import { renameOffered, useAutomaticOffered } from './renameRules';
import { projectLabel, terminalName } from './terminalName';
import { useKeyboardHeight } from './useKeyboardHeight';
import { StartupParametersForm, type ParamsPhase } from './StartupParametersForm';
import {
  applyFailure,
  chipLabel,
  confirmationStands,
  heldByAgent,
  paramsNote,
  paramsOf,
  paramsState,
  sameSet,
} from './startupParameters';
import {
  OpFence,
  closeError,
  closeLabel,
  ended,
  reason,
  relaunchError,
  relaunchNote,
  relaunchState,
  type OpKey,
} from './terminalActionRules';

type Phase = 'idle' | 'confirming' | 'relaunching' | 'closing';

/**
 * After a Relaunch request the switch stays on `target`, disabled, until a Terminal list
 * settles it. `rev` and `at` are the Host's list revision and this phone's clock when the
 * request settled.
 * - `unknown` (sent, no answer): a list showing `target` (the Relaunch took effect), or a
 *   list received at least `RELAUNCH_WINDOW_MS` after `at`. A list received earlier never
 *   settles it, even a newer one: it may predate the Relaunch. After `SETTLE_MS` the sheet
 *   says the outcome is unknown, and still waits.
 * - `answered`: a list received after the answer that agrees, or one received at least
 *   `RELAUNCH_WINDOW_MS` after it.
 */
interface Settle {
  target: boolean;
  until: 'answered' | 'unknown';
  rev: number;
  at: number;
  overdue: boolean;
}

/**
 * After a Startup Parameters Relaunch the sheet waits until a Terminal list shows `target`.
 * `rev` is the Host's list revision taken before the request was sent, `epoch` its session:
 * - `answered` (it relaunched): a list of the same session newer than `rev` that shows the
 *   set (also one that arrived before the answer), or any list received
 *   `RELAUNCH_WINDOW_MS` after `at`.
 * - `unknown` (sent, no answer; or relaunched but not confirmed saved): any list showing the
 *   set, or one received `RELAUNCH_WINDOW_MS` after `at`. After `SETTLE_MS` the sheet says
 *   the outcome is unknown.
 * A quiet Host need not send another list: `RELAUNCH_WINDOW_MS` after `at` the wait ends
 * anyway (`unknown`: the sheet keeps saying the outcome is unknown, `paramsUnresolved`).
 * A no-op answer (`false`) needs no wait. "Relaunched but not confirmed saved" is a notice
 * of its own (`paramsUnresolved`): a list that shows the set says nothing about the save.
 */
interface ParamsSettle {
  target: string[];
  until: 'answered' | 'unknown';
  rev: number;
  epoch: number | undefined;
  at: number;
  overdue: boolean;
}

/** After this long without a settling list, the sheet says the outcome is unknown. */
export const SETTLE_MS = 5000;

/**
 * A Relaunch the Daemon accepted has completed or failed this long after it was sent: the
 * core's Relaunch timeout (crates/ffi control.rs RELAUNCH_TIMEOUT), which covers the
 * Daemon's kill grace, the old process's exit and the new start. A list received this long
 * after the request settled shows its outcome.
 */
export const RELAUNCH_WINDOW_MS = 30_000;

function failureOf(e: unknown): RingFailure {
  return e instanceof RingError ? e.failure : { kind: 'internal', message: String(e) };
}

/** The header badge while the Terminal has Startup Parameters; its label lists them. */
export function ParamsBadge({ terminal }: { terminal: Terminal | null | undefined }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const list = paramsOf(terminal);
  if (!terminal || list.length === 0) {
    return null;
  }
  return (
    <Text testID="params-badge" accessibilityLabel={chipLabel(agentName(terminal.agent), list)} style={styles.badge}>
      {strings.params.chip}
    </Text>
  );
}

/** The header badge while the agent's permission prompts are skipped. */
export function SkipBadge({ terminal }: { terminal: Terminal | null | undefined }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  if (!terminal?.skipPermissions) {
    return null;
  }
  return (
    <Text testID="skip-badge" style={styles.badge}>
      {strings.terminalActions.skipBadge}
    </Text>
  );
}

export function TerminalActions({ hostKey, terminalId }: { hostKey: string; terminalId: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client, snapshot } = useRing();
  const router = useRouter();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const t = host?.terminals.find((x) => x.id === terminalId);
  const state = relaunchState(host, t);
  // What the latest render saw, for the checks after an await.
  const latest = useRef({ host, t });
  latest.current = { host, t };
  const fenceRef = useRef<OpFence | null>(null);
  if (!fenceRef.current) {
    fenceRef.current = new OpFence();
  }
  const fence = fenceRef.current;

  const [open, setOpen] = useState(false);
  // The sheet shows its actions, or the rename form or the parameters panel in their place.
  const [view, setView] = useState<'actions' | 'rename' | 'params' | 'move' | 'role'>('actions');
  const renaming = view === 'rename';
  const keyboard = useKeyboardHeight();
  const restore = useRename(hostKey, terminalId, () => undefined);
  const resetRestore = restore.reset;
  const { height: windowHeight } = useWindowDimensions();
  // The keyboard overlays the Modal's window on both platforms (Android draws edge to edge,
  // so the window is not resized), so the form lifts itself above it.
  const keyboardPad = view !== 'actions' ? keyboard : 0;
  const [phase, setPhase] = useState<Phase>('idle');
  const [target, setTarget] = useState<boolean | null>(null);
  const [settle, setSettle] = useState<Settle | null>(null);
  const [message, setMessage] = useState<string | null>(null);
  const [paramsPhase, setParamsPhase] = useState<ParamsPhase>('idle');
  const [paramsError, setParamsError] = useState<{ row: string | null; message: string } | null>(null);
  const [paramsSettle, setParamsSettle] = useState<ParamsSettle | null>(null);
  // The outcome of the last Apply stays unknown: not confirmed saved, or no list settled it.
  const [paramsUnresolved, setParamsUnresolved] = useState(false);
  // The Apply whose request may still be withdrawn.
  const applyOp = useRef<number | null>(null);
  // Close's question, in the sheet: the operation it reserved.
  const closeAsk = useRef<{ token: number; key: OpKey } | null>(null);
  const [asking, setAsking] = useState(false);
  // For a persistent Terminal: the user said that it may end anyway.
  const [sure, setSure] = useState(false);
  // What the user set the persistent switch to, until a list shows it.
  const [wanted, setWanted] = useState<boolean | null>(null);
  // A computer that does not know the mark closes it like every other one.
  const kept = t?.persistent === true && host?.features?.persistent === true;
  useEffect(() => setWanted(null), [kept]);
  const { locked, isLocked } = useAppLock();

  const keyNow = useCallback(
    (): OpKey => ({ hostKey, terminalId, epoch: latest.current.host?.sessionEpoch }),
    [hostKey, terminalId],
  );

  // Whatever ends a confirmation also withdraws an Apply that has not gone out yet.
  // Not revoked natively at the lifecycle transition for the moment before JS sees it: the
  // user confirmed this very Apply an instant before (accepted).
  const invalidate = useCallback(() => {
    fence.invalidate();
    const op = applyOp.current;
    if (op !== null) {
      client.cancelStartupParameters(op);
    }
  }, [fence, client]);

  // Leaving the screen, or the app going to the background, ends a confirmation.
  useFocusEffect(
    useCallback(
      () => () => {
        invalidate();
        setOpen(false);
      },
      [invalidate],
    ),
  );
  useEffect(() => {
    // Not `inactive`: iOS reports it while Face ID's own prompt is up. Not while the
    // prompt itself is up either (Android's PIN screen): a background still in effect once
    // it settles is checked then (onToggle).
    const sub = AppState.addEventListener('change', (s) => {
      if (s === 'background' && !authInProgress()) {
        invalidate();
      }
    });
    return () => sub.remove();
  }, [invalidate]);
  // Confirmations of this screen still being asked for.
  const aborts = useRef(new Set<AbortController>());
  useEffect(
    () => () => {
      invalidate();
      aborts.current.forEach((a) => a.abort());
    },
    [invalidate],
  );

  // The App lock's cover: nothing of this sheet stays above it, and nothing confirmed
  // before it sends.
  useEffect(() => {
    if (locked) {
      invalidate();
      aborts.current.forEach((a) => a.abort());
      setOpen(false);
    }
  }, [locked, invalidate]);

  // A closed sheet asks nothing any more.
  const endAsk = useCallback(() => {
    const c = closeAsk.current;
    closeAsk.current = null;
    setAsking(false);
    setSure(false);
    if (c) {
      fence.finish(c.token);
    }
  }, [fence]);
  useEffect(() => {
    if (!open) {
      endAsk();
      setView('actions');
      setParamsError(null);
      setParamsUnresolved(false);
      resetRestore();
    }
  }, [open, endAsk, resetRestore]);

  // A new session, a stale or changed list: a confirmation given before is not for this.
  useEffect(() => {
    const k = fence.key();
    if (k && (state === 'offline' || host?.sessionEpoch !== k.epoch || !t)) {
      invalidate();
    }
  }, [fence, invalidate, host, t, state]);

  // The switch shows the listed value again once a list settles it (see Settle).
  const listed = t?.skipPermissions === true;
  const revision = host?.listRevision ?? 0;
  const receivedAt = host?.syncedAtMs ?? 0;
  useEffect(() => {
    if (!settle) {
      return undefined;
    }
    const newer = revision > settle.rev;
    const late = newer && receivedAt >= settle.at + RELAUNCH_WINDOW_MS;
    const agrees = listed === settle.target && (settle.until === 'unknown' || newer);
    if (agrees || late) {
      setSettle(null);
      return undefined;
    }
    if (settle.overdue) {
      return undefined;
    }
    const timer = setTimeout(() => setSettle((cur) => (cur === settle ? { ...cur, overdue: true } : cur)), SETTLE_MS);
    return () => clearTimeout(timer);
  }, [settle, listed, revision, receivedAt]);

  // The parameters progress ends once a list shows them (see ParamsSettle).
  const listedParams = paramsOf(t);
  const listedKey = listedParams.join('\n');
  const epochNow = host?.sessionEpoch;
  useEffect(() => {
    if (!paramsSettle) {
      return undefined;
    }
    const shows = sameSet(listedParams, paramsSettle.target);
    const newer = revision > paramsSettle.rev;
    const late = newer && receivedAt >= paramsSettle.at + RELAUNCH_WINDOW_MS;
    const agrees =
      shows && (paramsSettle.until === 'unknown' || (newer && epochNow === paramsSettle.epoch));
    if (agrees || late) {
      setParamsSettle(null);
      return undefined;
    }
    // A quiet Host sends no other list: the wait ends at the Relaunch's window.
    const giveUp = setTimeout(
      () => {
        setParamsSettle((cur) => (cur === paramsSettle ? null : cur));
        if (paramsSettle.until === 'unknown') {
          setParamsUnresolved(true);
        }
      },
      Math.max(0, paramsSettle.at + RELAUNCH_WINDOW_MS - Date.now()),
    );
    const overdue = paramsSettle.overdue
      ? undefined
      : setTimeout(
          () => setParamsSettle((cur) => (cur === paramsSettle ? { ...cur, overdue: true } : cur)),
          SETTLE_MS,
        );
    return () => {
      clearTimeout(giveUp);
      if (overdue !== undefined) {
        clearTimeout(overdue);
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [paramsSettle, listedKey, revision, receivedAt, epochNow]);

  // A press delivered late (queued before the lock) opens nothing over the cover.
  const openSheet = () => {
    if (!isLocked()) {
      setOpen(true);
    }
  };

  const dismiss = useCallback(() => {
    invalidate();
    setOpen(false);
  }, [invalidate]);

  const onToggle = (value: boolean) => {
    if (state !== 'enabled' || phase !== 'idle' || paramsPhase !== 'idle' || settle || paramsSettle || isLocked()) {
      return;
    }
    const key = keyNow();
    // Reserved before anything is awaited: a second tap finds it taken.
    const token = fence.reserve(key);
    if (token === null) {
      return;
    }
    setTarget(value);
    setMessage(null);
    setPhase('confirming');
    void (async () => {
      let next: Settle | null = null;
      try {
        // This screen going away ends its own hold on the app's lifecycle.
        const abort = new AbortController();
        aborts.current.add(abort);
        let c;
        try {
          c = await confirmFresh(value ? strings.biometric.promptOn : strings.biometric.promptOff, abort.signal);
        } finally {
          aborts.current.delete(abort);
        }
        if (c !== 'confirmed') {
          if (c === 'unavailable' || c === 'no-credential') {
            setMessage(strings.biometric.unavailable);
          } else if (c === 'failed') {
            setMessage(strings.biometric.failed);
          }
          return;
        }
        // The app really left the foreground (still away once the prompt settled).
        if (AppState.currentState !== 'active') {
          fence.invalidate();
        }
        const now = latest.current;
        if (!fence.valid(token, key) || relaunchState(now.host, now.t) !== 'enabled' || now.host?.sessionEpoch !== key.epoch) {
          return;
        }
        setPhase('relaunching');
        // The list revision before the request is sent (a list that arrives before the
        // answer counts), the clock once it settled: see Settle.
        const rev = latest.current.host?.listRevision ?? 0;
        const mark = () => ({ rev, at: Date.now(), overdue: false });
        try {
          // The core sends it only on this session, for this Terminal still eligible.
          const changed = await client.relaunch(key.hostKey, key.terminalId, value, key.epoch ?? 0);
          // `false`: it already had that value (the Desktop changed it first): no wait.
          next = changed ? { target: value, until: 'answered', ...mark() } : null;
        } catch (e) {
          const msg = relaunchError(failureOf(e), latest.current.host?.member.name ?? '');
          if (msg === null) {
            // It may have happened: no retry offered, a list says (see Settle).
            next = { target: value, until: 'unknown', ...mark() };
          } else {
            setMessage(msg);
          }
        }
      } finally {
        fence.finish(token);
        setSettle(next);
        setTarget(null);
        setPhase('idle');
      }
    })();
  };

  const onApplyParams = (list: string[], typed: string[]) => {
    const pstate = paramsState(latest.current.host, latest.current.t);
    if (pstate !== 'enabled' || paramsPhase !== 'idle' || phase !== 'idle' || settle || paramsSettle || isLocked()) {
      return;
    }
    const key = keyNow();
    // One fence for both Relaunches, reserved before anything is awaited.
    const token = fence.reserve(key);
    if (token === null) {
      return;
    }
    const captured = latest.current.t;
    const agent = captured?.agent ?? '';
    const agentLabel = agentName(captured?.agent);
    const session = captured?.sessionId ?? '';
    const specAtTap = paramsOf(captured);
    setParamsError(null);
    setParamsUnresolved(false);
    setParamsPhase('confirming');
    // What the app's lifecycle did during this prompt and after it (confirmationStands).
    const during: string[] = [];
    const after: string[] = [];
    let prompting = true;
    const lifecycle = AppState.addEventListener('change', (st) => (prompting ? during : after).push(st));
    void (async () => {
      let next: ParamsSettle | null = null;
      try {
        const abort = new AbortController();
        aborts.current.add(abort);
        let c;
        try {
          // A fresh confirmation for every Apply: nothing is cached or reused.
          c = await confirmFresh(strings.params.confirm.reason(agentLabel), abort.signal);
        } finally {
          aborts.current.delete(abort);
          prompting = false;
        }
        if (c !== 'confirmed') {
          if (c === 'unavailable' || c === 'no-credential') {
            setParamsError({ row: null, message: strings.params.confirm.unavailable });
          } else if (c === 'failed') {
            setParamsError({ row: null, message: strings.params.confirm.failed });
          } else {
            setParamsError({ row: null, message: strings.params.confirm.cancelled });
          }
          return;
        }
        // Valid only for this prompt: a real departure (or an ambiguous one) voids it.
        if (!confirmationStands(Platform.OS, during, after, AppState.currentState)) {
          invalidate();
          setParamsError({ row: null, message: strings.params.confirm.cancelled });
          return;
        }
        const now = latest.current;
        if (
          !fence.valid(token, key) ||
          paramsState(now.host, now.t) !== 'enabled' ||
          now.host?.sessionEpoch !== key.epoch ||
          now.t?.sessionId !== session
        ) {
          return;
        }
        // The list changed during the prompt: the panel says so, a new Apply is needed.
        if (!sameSet(paramsOf(now.t), specAtTap)) {
          return;
        }
        setParamsPhase('applying');
        // Registered with the core before the call: a withdrawal is kept until it is used.
        const op = client.beginStartupParameters();
        const base = { target: list, rev: now.host?.listRevision ?? 0, epoch: key.epoch, at: 0, overdue: false };
        applyOp.current = op;
        try {
          // The core sends it only on this session, for this agent session, promptly or not at all.
          const changed = await client.applyStartupParameters(key.hostKey, key.terminalId, list, session, key.epoch ?? 0, op);
          void client.addOfferedParameters(agent, typed).catch(() => undefined);
          setView('actions');
          next = changed ? { ...base, until: 'answered', at: Date.now() } : null;
        } catch (e) {
          const f = failureOf(e);
          const shown = applyFailure(f, agentLabel, latest.current.host?.member.name ?? '', list);
          if (shown === null) {
            // It may have happened: no retry offered, a list says (see ParamsSettle).
            setView('actions');
            if (f.kind === 'indeterminate' && f.reason === 'not-durable') {
              // Relaunched, not confirmed saved: a list can't clear that.
              setParamsUnresolved(true);
            }
            next = { ...base, until: 'unknown', at: Date.now() };
          } else if (!(f.kind === 'stale' && f.reason === 'cancelled')) {
            setParamsError(shown);
          }
        } finally {
          applyOp.current = null;
        }
      } finally {
        lifecycle.remove();
        fence.finish(token);
        setParamsSettle(next);
        setParamsPhase('idle');
      }
    })();
  };

  const onRemoveOffered = (entry: string) => {
    const agent = latest.current.t?.agent;
    if (!agent || isLocked()) {
      return;
    }
    // Changes nothing on any computer: no confirmation. Refused (held now): the X goes.
    void client.removeOfferedParameter(agent, entry).catch(() => undefined);
  };

  const onPersist = (on: boolean) => {
    if (!t || state === 'offline' || phase !== 'idle' || wanted !== null || isLocked()) {
      return;
    }
    setWanted(on);
    setMessage(null);
    client.persistTerminal(hostKey, terminalId, on, keyNow().epoch ?? 0).then(
      // The list came before the answer, or comes soon.
      () => setTimeout(() => setWanted(null), 1000),
      (e: unknown) => {
        setWanted(null);
        setMessage(strings.terminalActions.persistentFailed(reason(failureOf(e))));
      },
    );
  };

  const doClose = async (token: number, key: OpKey, persistent = false) => {
    try {
      if (!fence.valid(token, key)) {
        return;
      }
      setPhase('closing');
      setMessage(null);
      try {
        await client.closeTerminal(key.hostKey, key.terminalId, key.epoch ?? 0, persistent);
        setOpen(false);
        router.replace('/inbox');
      } catch (e) {
        setMessage(closeError(failureOf(e), latest.current.host?.member.name ?? ''));
      }
    } finally {
      fence.finish(token);
      setPhase('idle');
    }
  };

  const onClose = () => {
    if (!t || state === 'offline' || phase !== 'idle' || isLocked()) {
      return;
    }
    const key = keyNow();
    const token = fence.reserve(key);
    if (token === null) {
      return;
    }
    if (ended(t) && !kept) {
      // Nothing left to stop: Remove needs no confirmation.
      void doClose(token, key);
      return;
    }
    closeAsk.current = { token, key };
    setAsking(true);
  };

  const confirmClose = () => {
    // It can be marked while the usual question is open: that one is not enough then.
    if (kept && !sure) {
      return;
    }
    const c = closeAsk.current;
    closeAsk.current = null;
    setAsking(false);
    setSure(false);
    if (c && isLocked()) {
      fence.finish(c.token);
      return;
    }
    if (c) {
      void doClose(c.token, c.key, kept);
    }
  };

  if (!t) {
    return null;
  }

  const shown = target ?? settle?.target ?? listed;
  const canRename = renameOffered(host, t);
  const canRestore = useAutomaticOffered(host, t);
  const canMove = host?.features?.projects === true && state !== 'offline' && phase === 'idle';
  const hasRoles = !!t.agent && host?.features?.roles === true;
  const canGive = hasRoles && state !== 'offline' && phase === 'idle';
  const restoring = restore.phase !== 'idle';
  const busy = phase !== 'idle' || settle !== null || paramsPhase !== 'idle' || paramsSettle !== null;
  const note = relaunchNote(state, host, t);
  const pState = paramsState(host, t);
  const pNote = paramsNote(pState, host);
  const pList = paramsOf(t);
  const offered = (t.agent ? snapshot.offeredParameters?.[t.agent] : undefined) ?? [];
  const progress =
    phase === 'relaunching' || settle !== null || paramsPhase === 'applying' || paramsSettle !== null
      ? strings.terminalActions.relaunching
      : phase === 'closing'
        ? strings.terminalActions.closing
        : null;

  return (
    <>
      <Pressable
        testID="terminal-actions"
        accessibilityRole="button"
        accessibilityLabel={strings.terminalActions.openA11y}
        hitSlop={8}
        onPress={openSheet}
        style={styles.button}
      >
        <View style={styles.dot} />
        <View style={styles.dot} />
        <View style={styles.dot} />
      </Pressable>
      <Modal visible={open && !locked} transparent animationType="fade" onRequestClose={dismiss}>
        <Pressable testID="terminal-actions-backdrop" style={styles.backdrop} onPress={dismiss} />
        <ScrollView
          testID="terminal-actions-sheet"
          keyboardShouldPersistTaps="handled"
          style={[styles.sheetScroll, { maxHeight: windowHeight * 0.85 - keyboardPad, marginBottom: keyboardPad }]}
          contentContainerStyle={styles.sheet}
        >
          {renaming ? (
            <RenameForm
              hostKey={hostKey}
              terminalId={terminalId}
              initial={terminalName(t)}
              onDone={() => setOpen(false)}
              onCancel={() => setView('actions')}
            />
          ) : view === 'move' && host ? (
            <MoveForm host={host} terminal={t} onDone={() => setOpen(false)} onCancel={() => setView('actions')} />
          ) : view === 'role' && host ? (
            <RoleForm host={host} terminal={t} onDone={() => setOpen(false)} onCancel={() => setView('actions')} />
          ) : view === 'params' && t.agent ? (
            <StartupParametersForm
              agent={t.agent}
              agentLabel={agentName(t.agent)}
              spec={pList}
              session={t.sessionId}
              offered={offered}
              held={heldByAgent(snapshot)}
              blocked={pNote ?? (paramsPhase === 'idle' && busy ? strings.terminalActions.relaunching : null)}
              working={t.agentStatus === 'working'}
              phase={paramsPhase}
              error={paramsError}
              check={(text) => client.checkStartupParameter(text)}
              onApply={onApplyParams}
              onRemove={onRemoveOffered}
              onEdit={() => setParamsError(null)}
              onCancel={() => {
                // During the prompt: nothing is sent (the fence is invalidated).
                invalidate();
                aborts.current.forEach((a) => a.abort());
                setParamsError(null);
                setView('actions');
              }}
            />
          ) : (
          <>
          {canRename ? (
            <Pressable
              testID="rename-terminal"
              accessibilityRole="button"
              accessibilityLabel={strings.rename.actionA11y}
              accessibilityState={{ disabled: busy || restoring }}
              disabled={busy || restoring}
              onPress={() => setView('rename')}
              style={[styles.action, busy || restoring ? styles.disabled : null]}
            >
              <Text style={styles.cancel}>{strings.rename.action}</Text>
            </Pressable>
          ) : null}
          {canRestore || restoring ? (
            <Pressable
              testID="use-automatic-name"
              accessibilityRole="button"
              accessibilityLabel={strings.rename.useAutomaticA11y}
              accessibilityState={{ disabled: busy || restoring, busy: restoring }}
              disabled={busy || restoring || !canRestore}
              onPress={() => void restore.run(null)}
              style={[styles.action, busy || restoring || !canRestore ? styles.disabled : null]}
            >
              <Text style={styles.cancel}>{strings.rename.useAutomatic}</Text>
            </Pressable>
          ) : null}
          {restoring ? (
            <Text testID="rename-restore-progress" accessibilityLiveRegion="polite" style={styles.note}>
              {restore.phase === 'saving' ? strings.rename.restoring : strings.rename.waiting}
            </Text>
          ) : null}
          {restore.notice ? (
            <Text testID="rename-restore-notice" accessibilityLiveRegion="polite" style={styles.note}>
              {restore.notice}
            </Text>
          ) : null}
          {restore.error ? (
            <Text testID="rename-restore-error" accessibilityLiveRegion="assertive" style={styles.error}>
              {restore.error}
            </Text>
          ) : null}
          <Pressable
            testID="move-open"
            accessibilityRole="button"
            accessibilityState={{ disabled: !canMove }}
            disabled={!canMove}
            onPress={() => setView('move')}
            style={[styles.paramsRow, !canMove && host?.features?.projects ? styles.disabled : null]}
          >
            <View style={styles.paramsText}>
              <Text style={styles.label}>{strings.project.move}</Text>
              <Text testID="move-current" numberOfLines={2} style={styles.hint}>
                {host?.features && !host.features.projects ? strings.project.oldHost(host.member.name) : projectLabel(t)}
              </Text>
            </View>
            <Text style={styles.chevron}>›</Text>
          </Pressable>
          {hasRoles ? (
            <Pressable
              testID="role-open"
              accessibilityRole="button"
              accessibilityState={{ disabled: !canGive }}
              disabled={!canGive}
              onPress={() => setView('role')}
              style={[styles.paramsRow, !canGive ? styles.disabled : null]}
            >
              <View style={styles.paramsText}>
                <Text style={styles.label}>{strings.role.title}</Text>
                <Text testID="role-current" numberOfLines={2} style={styles.hint}>{t.roleName ?? strings.role.none}</Text>
              </View>
              <Text style={styles.chevron}>›</Text>
            </Pressable>
          ) : null}
          {host?.features?.persistent ? (
            <>
              <View style={styles.row}>
                <Text style={styles.label}>{strings.terminalActions.persistentSwitch}</Text>
                <ThemedSwitch
                  testID="persistent-switch"
                  accessibilityLabel={strings.terminalActions.persistentSwitch}
                  value={wanted ?? kept}
                  disabled={state === 'offline' || busy || wanted !== null}
                  onValueChange={onPersist}
                />
              </View>
              <Text style={styles.hint}>{strings.terminalActions.persistentHint}</Text>
            </>
          ) : null}
          <View style={styles.row}>
            <Text style={styles.label}>{strings.terminalActions.skipPermissions}</Text>
            <ThemedSwitch
              testID="skip-switch"
              accessibilityLabel={strings.terminalActions.skipPermissions}
              value={shown}
              disabled={state !== 'enabled' || busy}
              onValueChange={onToggle}
            />
          </View>
          <Text style={styles.hint}>{strings.terminalActions.skipPermissionsHint}</Text>
          {t.agent ? (
            <Pressable
              testID="params-open"
              accessibilityRole="button"
              accessibilityLabel={strings.params.button}
              accessibilityHint={pNote ?? undefined}
              accessibilityState={{ disabled: pState !== 'enabled' || busy }}
              disabled={pState !== 'enabled' || busy}
              onPress={() => {
                setParamsError(null);
                setView('params');
              }}
              style={[styles.paramsRow, pState !== 'enabled' || busy ? styles.disabled : null]}
            >
              <View style={styles.paramsText}>
                <Text style={styles.label}>{strings.params.button}</Text>
                <Text
                  testID="params-current"
                  accessibilityLabel={`${strings.params.current}: ${pList.length > 0 ? pList.join(' ') : strings.params.popover.empty}`}
                  numberOfLines={2}
                  style={styles.hint}
                >
                  {pList.length > 0 ? pList.join(' ') : strings.params.popover.empty}
                </Text>
              </View>
              <Text style={styles.chevron}>›</Text>
            </Pressable>
          ) : null}
          {t.artifacts?.length ? (
            <Pressable
              testID="artifacts-open"
              accessibilityRole="button"
              accessibilityLabel={`${strings.artifacts.title}, ${strings.artifacts.count(t.artifacts.length)}`}
              onPress={() => {
                setOpen(false);
                router.push(artifactsRoute(hostKey, terminalId) as never);
              }}
              style={styles.paramsRow}
            >
              <View style={styles.paramsText}>
                <Text style={styles.label}>{strings.artifacts.title}</Text>
                <Text numberOfLines={1} style={styles.hint}>{strings.artifacts.count(t.artifacts.length)}</Text>
              </View>
              <Text style={styles.chevron}>›</Text>
            </Pressable>
          ) : null}
          {accessOffered(host, t) ? (
            <Pressable
              testID="access-open"
              accessibilityRole="button"
              accessibilityLabel={strings.access.action.item}
              accessibilityState={{ disabled: busy }}
              disabled={busy}
              onPress={() => {
                setOpen(false);
                router.push(accessRoute(hostKey, terminalId) as never);
              }}
              style={[styles.paramsRow, busy ? styles.disabled : null]}
            >
              <View style={styles.paramsText}>
                <Text style={styles.label}>{strings.access.action.item}</Text>
                {accessMarkLabels(accessMarks(t)).length > 0 ? (
                  <Text testID="access-open-marks" numberOfLines={1} style={styles.hint}>
                    {accessMarkLabels(accessMarks(t)).join(' · ')}
                  </Text>
                ) : null}
              </View>
              <Text style={styles.chevron}>›</Text>
            </Pressable>
          ) : null}
          {t.agent && pNote && pNote !== note ? (
            <Text testID="params-note" style={styles.note}>
              {pNote}
            </Text>
          ) : null}
          {note ? (
            <Text testID="terminal-actions-note" style={styles.note}>
              {note}
            </Text>
          ) : null}
          {settle?.until === 'unknown' && settle.overdue ? (
            <Text testID="terminal-actions-unknown" style={styles.note}>
              {strings.terminalActions.unknownOutcome}
            </Text>
          ) : null}
          {(paramsSettle?.until === 'unknown' && paramsSettle.overdue) || paramsUnresolved ? (
            <Text testID="params-unknown" style={styles.note}>
              {strings.params.unknownOutcome}
            </Text>
          ) : null}
          {progress ? (
            <Text testID="terminal-actions-progress" style={styles.note}>
              {progress}
            </Text>
          ) : null}
          {message ? (
            <Text testID="terminal-actions-message" style={styles.error}>
              {message}
            </Text>
          ) : null}
          {asking ? (
            <View testID="close-confirm" style={styles.confirm}>
              <Text style={styles.label}>
                {kept ? strings.terminalActions.persistentTitle(ended(t)) : strings.terminalActions.closeConfirmTitle}
              </Text>
              <Text style={styles.hint}>
                {kept
                  ? strings.terminalActions.persistentBody(agentName(t.agent), host?.member.name ?? '', ended(t))
                  : strings.terminalActions.closeConfirmBody(agentName(t.agent), host?.member.name ?? '')}
              </Text>
              {kept ? (
                <View style={styles.row}>
                  <Text style={styles.label}>{strings.terminalActions.persistentSure(ended(t))}</Text>
                  <ThemedSwitch
                    testID="close-persistent-sure"
                    accessibilityLabel={strings.terminalActions.persistentSure(ended(t))}
                    value={sure}
                    onValueChange={setSure}
                  />
                </View>
              ) : null}
              <Pressable
                testID="close-confirm-ok"
                accessibilityRole="button"
                accessibilityState={{ disabled: kept && !sure }}
                disabled={kept && !sure}
                onPress={confirmClose}
                style={[styles.action, kept && !sure ? styles.disabled : null]}
              >
                <Text style={styles.destructive}>{closeLabel(t)}</Text>
              </Pressable>
              <Pressable testID="close-confirm-cancel" accessibilityRole="button" onPress={endAsk} style={styles.action}>
                <Text style={styles.cancel}>{strings.terminalActions.cancel}</Text>
              </Pressable>
            </View>
          ) : (
            <Pressable
              testID="close-terminal"
              accessibilityRole="button"
              disabled={state === 'offline' || busy}
              onPress={onClose}
              style={[styles.action, state === 'offline' || busy ? styles.disabled : null]}
            >
              <Text style={styles.destructive}>{closeLabel(t)}</Text>
            </Pressable>
          )}
          {!asking ? <Pressable testID="terminal-actions-dismiss" accessibilityRole="button" onPress={dismiss} style={styles.action}>
            <Text style={styles.cancel}>{strings.terminalActions.cancel}</Text>
          </Pressable> : null}
          </>
          )}
        </ScrollView>
      </Modal>
    </>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  button: { minHeight: 48, flexDirection: 'row', alignItems: 'center', gap: 3, paddingHorizontal: 10, paddingVertical: 12 },
  dot: { width: 5, height: 5, borderRadius: 3, backgroundColor: palette.accent },
  backdrop: { flex: 1, backgroundColor: palette.scrim },
  sheetScroll: { flexGrow: 0, backgroundColor: palette.surface, borderTopLeftRadius: 14, borderTopRightRadius: 14 },
  sheet: { padding: 16, gap: 10 },
  row: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 12 },
  paramsRow: { flexDirection: 'row', alignItems: 'center', gap: 12, minHeight: 48 },
  paramsText: { flex: 1, gap: 2 },
  chevron: { color: palette.text2, fontSize: 22 },
  label: { fontSize: 16, fontWeight: '600', color: palette.text, flexShrink: 1 },
  hint: { color: palette.text2, fontSize: 13, lineHeight: 18 },
  note: { color: palette.accentText, backgroundColor: palette.accentTint, padding: 8, borderRadius: 6 },
  error: { color: palette.danger },
  action: { minHeight: 48, paddingVertical: 12, alignItems: 'center' },
  confirm: { gap: 6, padding: 10, borderRadius: 8, backgroundColor: palette.dangerTint },
  disabled: { opacity: 0.4 },
  destructive: { color: palette.danger, fontSize: 16, fontWeight: '600' },
  cancel: { color: palette.accent, fontSize: 16 },
  badge: {
    color: palette.accentText,
    backgroundColor: palette.accentTint,
    fontSize: 12,
    fontWeight: '600',
    paddingHorizontal: 6,
    paddingVertical: 1,
    borderRadius: 4,
    overflow: 'hidden',
  },
});
