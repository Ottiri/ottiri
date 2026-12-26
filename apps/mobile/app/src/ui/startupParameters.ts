// Startup Parameters on the Mobile: when the panel may apply, its draft, the
// offered list's X, the texts of a failed Apply and the badge's label. Pure: no React, no
// client. It follows the Desktop's src/tabs/startupParameters.ts where the rules are the same.
// A Startup Parameter is the text as the user typed it, trimmed: one entry, such as
// `--model opus`. The computer splits it into words and refuses what it cannot take.
import type { Host, ParamCheck, RingFailure, Snapshot, Terminal } from '../ring/types';
import { strings } from '../strings';
import { reason } from './terminalActionRules';

/** The most Startup Parameters a session has (ottiri-protocol STARTUP_PARAMETERS_MAX). */
export const MAX_PARAMS = 16;

export type ParamsState = 'enabled' | 'needs-session' | 'offline';

/**
 * Whether the parameters panel may apply. The skip switch's offline rule (a current list of
 * a ready session whose `hello` is known); an ended Terminal with a session is enabled (it
 * starts again); every agent, no capability check.
 */
export function paramsState(host: Host | undefined, t: Terminal | undefined): ParamsState {
  if (!host || !t || host.session.kind !== 'ready' || host.stale || !host.terminals.some((x) => x.id === t.id)) {
    return 'offline';
  }
  if (!host.features) {
    return 'offline';
  }
  if (!t.agent || t.hasSession !== true || !t.sessionId) {
    return 'needs-session';
  }
  return 'enabled';
}

/** Why the panel cannot apply, for a state that is not `enabled`. */
export function paramsNote(state: ParamsState, host: Host | undefined): string | null {
  switch (state) {
    case 'enabled':
      return null;
    case 'needs-session':
      return strings.terminalActions.needsSession;
    default:
      return strings.terminalActions.notConnected(host?.member.name ?? '');
  }
}

/** The live spec's list (ADR-0001); [] when none. */
export function paramsOf(t: Terminal | undefined | null): string[] {
  return [...(t?.startupParameters ?? [])];
}

/** Order-insensitive equality of two lists of entries (entries never repeat). */
export function sameSet(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) {
    return false;
  }
  const s = new Set(a);
  return b.every((e) => s.has(e));
}

// ---- The panel's draft --------------------------------------------------------------------

export interface ParamsDraft {
  /** The spec when the draft was made or last followed. */
  base: string[];
  /** Ticked entries, in the order the user ticked or typed them. */
  ticked: string[];
  /** Entries the user typed in this panel. */
  typed: string[];
  /** The user changed something. */
  touched: boolean;
  /** The spec changed under a touched draft. */
  changedElsewhere: boolean;
}

export type DraftError = 'tooLong' | 'control' | 'tooMany';

export function initDraft(spec: readonly string[]): ParamsDraft {
  return { base: [...spec], ticked: [...spec], typed: [], touched: false, changedElsewhere: false };
}

/**
 * A new spec arrived while the panel is open: an untouched draft follows it; a touched one
 * keeps the user's ticks and says so when the spec really changed.
 */
export function followSpec(d: ParamsDraft, spec: readonly string[]): ParamsDraft {
  if (sameSet(d.base, spec)) {
    return d;
  }
  if (!d.touched) {
    return initDraft(spec);
  }
  return { ...d, base: [...spec], changedElsewhere: true };
}

function tick(d: ParamsDraft, entry: string, typed: boolean): { draft: ParamsDraft } | { error: DraftError } {
  const nextTyped = typed && !d.typed.includes(entry) ? [...d.typed, entry] : d.typed;
  if (d.ticked.includes(entry)) {
    return { draft: { ...d, typed: nextTyped, touched: true } };
  }
  // The limit applies to ticking.
  if (d.ticked.length >= MAX_PARAMS) {
    return { error: 'tooMany' };
  }
  return { draft: { ...d, ticked: [...d.ticked, entry], typed: nextTyped, touched: true } };
}

/** Ticks or unticks `entry`. */
export function toggle(d: ParamsDraft, entry: string): ParamsDraft | { error: 'tooMany' } {
  if (d.ticked.includes(entry)) {
    return { ...d, ticked: d.ticked.filter((e) => e !== entry), touched: true };
  }
  const r = tick(d, entry, false);
  return 'draft' in r ? r.draft : { error: 'tooMany' };
}

/**
 * Adds a typed entry (checked by `check`), ticked; an entry already among the rows is only
 * ticked. Empty text gives no message (Add is disabled for it): `{ error: null }`.
 */
export function addTyped(
  d: ParamsDraft,
  check: ParamCheck,
  listed: readonly string[],
): { draft: ParamsDraft } | { error: DraftError | null } {
  if (!check.ok) {
    return { error: check.reason === 'empty' ? null : check.reason === 'too-long' ? 'tooLong' : 'control' };
  }
  return tick(d, check.entry, !listed.includes(check.entry));
}

/**
 * What Apply sends: the spec's entries that stay ticked, in spec order, then the other ticked
 * entries in display order. The argv order of kept entries never changes.
 */
export function applyList(d: ParamsDraft, spec: readonly string[], display: readonly string[]): string[] {
  const ticked = new Set(d.ticked);
  const kept = spec.filter((e) => ticked.has(e));
  const keptSet = new Set(kept);
  const added = display.filter((e) => ticked.has(e) && !keptSet.has(e));
  const rest = d.ticked.filter((e) => !keptSet.has(e) && !added.includes(e));
  return [...kept, ...added, ...rest];
}

/** Apply would change the Terminal's set (from the payload). */
export function isDirty(d: ParamsDraft, spec: readonly string[], display: readonly string[]): boolean {
  return !sameSet(applyList(d, spec, display), spec);
}

/** The typed entries that Apply sends: only these join the offered list. */
export function typedSent(d: ParamsDraft, sent: readonly string[]): string[] {
  return d.typed.filter((e) => sent.includes(e));
}

/**
 * The rows: the offered list in its order, then spec entries missing from it, then the typed
 * ones, then any other ticked entry (a ticked row never disappears). No duplicates.
 */
export function displayList(offered: readonly string[], spec: readonly string[], d: ParamsDraft): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  for (const e of [...offered, ...spec, ...d.typed, ...d.ticked]) {
    if (!seen.has(e)) {
      seen.add(e);
      out.push(e);
    }
  }
  return out;
}

// ---- The offered list ---------------------------------------------------------------------

/** Entries held per agent by every Terminal in the snapshot (current and last known lists). */
export function heldByAgent(s: Snapshot): Map<string, Set<string>> {
  const held = new Map<string, Set<string>>();
  for (const h of s.hosts) {
    for (const t of h.terminals) {
      if (!t.agent) {
        continue;
      }
      for (const e of t.startupParameters ?? []) {
        let set = held.get(t.agent);
        if (!set) {
          set = new Set();
          held.set(t.agent, set);
        }
        set.add(e);
      }
    }
  }
  return held;
}

/** An offered entry has an X exactly while no Terminal of this agent holds it. */
export function removable(entry: string, agent: string, held: Map<string, Set<string>>): boolean {
  return !held.get(agent)?.has(entry);
}

// ---- A failed Apply -----------------------------------------------------------------------

const REFUSAL_TEXT: Record<string, (entry: string) => string> = {
  managed: strings.params.refusal.managed,
  skipPermissions: strings.params.refusal.skipPermissions,
  bareSeparator: strings.params.refusal.bareSeparator,
  cannotSplit: strings.params.refusal.cannotSplit,
  notOption: strings.params.refusal.notOption,
  movesSession: strings.params.refusal.movesSession,
  secret: strings.params.refusal.secret,
  tooMany: strings.params.refusal.tooMany,
  duplicate: strings.params.refusal.duplicate,
  inlineConfig: strings.params.refusal.inlineConfig,
  shellValue: strings.params.refusal.shellValue,
  tooLong: () => strings.params.invalid.tooLong,
  control: () => strings.params.invalid.control,
};

/** This phone's text for a refusal's code; the computer's English reason for a code without one. */
export function refusalText(entry: string, code: string, english: string): string {
  const f = Object.prototype.hasOwnProperty.call(REFUSAL_TEXT, code) ? REFUSAL_TEXT[code] : undefined;
  return f ? f(entry) : english || code;
}

/** Refusals shown for the whole panel, never on a row. */
const SHEET_LEVEL = new Set(['secret', 'inlineConfig', 'shellValue']);

/**
 * The text for a failed Apply: `{ row, message }`. `row` is the sent entry the refusal names
 * exactly (that row is marked), else null (the panel shows it; always so for an entry the
 * computer shortened, such as a credential). `null`: the outcome is unknown (the sheet waits
 * for a list instead of offering a retry).
 */
export function applyFailure(
  f: RingFailure,
  agent: string,
  hostName: string,
  sent: readonly string[],
): { row: string | null; message: string } | null {
  switch (f.kind) {
    case 'parameter-refused':
      return {
        // A shortened entry (a credential) or a whole-config refusal is never a row's, even
        // when its text happens to equal a typed row.
        row: !SHEET_LEVEL.has(f.code) && sent.includes(f.entry) ? f.entry : null,
        message: strings.params.refused(agent, refusalText(f.entry, f.code, f.reason)),
      };
    case 'invalid-parameter': {
      const text =
        f.reason === 'too-long'
          ? strings.params.invalid.tooLong
          : f.reason === 'control'
            ? strings.params.invalid.control
            : f.reason === 'too-many'
              ? strings.params.invalid.tooMany
              : f.reason === 'duplicate'
                ? strings.params.refusal.duplicate(duplicateOf(sent))
                : strings.params.failed(f.reason);
      return { row: null, message: f.reason === 'empty' ? strings.params.failed(f.reason) : text };
    }
    case 'indeterminate':
      return null;
    case 'host-offline':
    case 'unknown-host':
    case 'stale':
      return { row: null, message: strings.terminalActions.notConnected(hostName) };
    default:
      return { row: null, message: strings.params.failed(reason(f)) };
  }
}

/** The first entry `sent` lists twice (after trimming). */
function duplicateOf(sent: readonly string[]): string {
  const seen = new Set<string>();
  for (const e of sent.map((x) => x.trim())) {
    if (seen.has(e)) {
      return e;
    }
    seen.add(e);
  }
  return '';
}

/** The badge's accessibility label: the agent and the entries, one per line. */
export function chipLabel(agent: string, entries: readonly string[]): string {
  return strings.params.chipTooltip(agent, entries.join('\n'));
}

// ---- The confirmation's own lifecycle ------------------------------------------------------

/**
 * What the app went through while one Apply's prompt was up, and after it: whether the
 * confirmation still stands for this prompt. Strict on both platforms: any `background`
 * during the prompt or after it, or not `active` once it settled, voids it.
 * - iOS never leaves the foreground for Face ID or the passcode (it reports `inactive`).
 * - Android's biometric prompt and, from Android 11, its PIN, pattern or password fallback
 *   are system dialogs over the app (`blur`, no `background`). No signal tells a credential
 *   screen that is an activity of its own (older Android) from the user leaving through
 *   Home: both are `background` then `active`, so both void it; there the PIN fallback
 *   needs a second Apply.
 */
export function confirmationStands(
  _platform: string,
  during: readonly string[],
  after: readonly string[],
  stateNow: string,
): boolean {
  return stateNow === 'active' && !during.includes('background') && !after.includes('background');
}
