// This phone's Chat View replies, per Terminal and in memory only: the draft, the replies
// not yet shown in the conversation, and the composer's notice. They live outside the
// screens, so a reply sent before switching to the Terminal View still completes and still
// shows on the way back; and every change happens synchronously here, so a second press
// before React re-renders finds nothing left to send.
//
// - **One owner per text.** Send takes the draft (it is empty for the next press); Retry
//   takes a not-sent reply (it is `sending` for the next press). Only the outcome of a
//   reply's latest delivery counts.
// - **A restored draft belongs to its reply.** A not-sent reply's text goes back into an
//   empty box tied to that reply: sending it from the box is that reply's retry (or, edited,
//   replaces it), never a second, independent attempt.
// - **Fenced by the Ring.** Forget, a removed phone and the end of the app's Ring client
//   clear everything (`clearReplies`); outcomes of deliveries started before are dropped.
// - **Held by the computer.** A reply the agent cannot take yet waits on
//   the computer: its progress makes it `queued`, then `sending` again while it is typed
//   (only the current attempt's progress counts, and only while it is on its way); whether
//   the agent worked when it was typed is recorded then (`noteWorking`). Cancel (or Edit)
//   on a queued reply takes it back: with the box empty it leaves the list and its text and
//   photo go back into the box; otherwise it stays as a not-sent reply (Edit or Try again
//   takes it, as for one that came back). A reply that came back for another reason is not sent, as one
//   refused at once. Each attempt has its own reply id; nothing is sent again by itself.
// - **Photos.** A photo attached to the draft goes with Send to its reply, which owns
//   it from then on; a not-sent reply's photo goes back into the box with its text (an
//   unknown outcome's does not). The photo's file in the app's cache (its thumbnail) is
//   deleted once nothing here holds it any more: the reply showed in the conversation, the
//   chip was removed, or everything was cleared.
import { useSyncExternalStore } from 'react';
import { deletePhotoFile } from '../photo/files';
import type { ChatEvent, ReplyProgress, RingClient, RingFailure } from '../ring/types';
import {
  onItsWay,
  pendingAppend,
  pendingOutcome,
  pendingQueued,
  pendingReset,
  personMessage,
  replyFailureOf,
  replyIndeterminate,
  type PendingReply,
} from './chat';
import type { PhotoAttachment } from './photo';

/** A line under the composer: why the last reply could not go. */
export interface ReplyNotice {
  failure: RingFailure;
  /** Offer the Terminal View (a waiting reply came back: the agent was not ready for it). */
  toTerminal: boolean;
  /** The reply it is about: its reason shows here, not on its row; it goes with the reply. */
  key?: string;
}

export interface TerminalReplies {
  draft: string;
  /** The photo attached to the draft. */
  photo?: PhotoAttachment;
  /** The not-sent reply whose text the draft was restored from (until it is sent or cleared). */
  draftOf?: string;
  /** Not yet shown in the conversation, oldest first. */
  pending: PendingReply[];
  notice: ReplyNotice | null;
  /** User entries already credited to replies (append ids since the last reset). */
  counted: Set<string>;
}

const EMPTY: TerminalReplies = { draft: '', pending: [], notice: null, counted: new Set() };

let generation = 0;
let seq = 0;
const store = new Map<string, TerminalReplies>();
/** Per Terminal: whether its agent works now (`noteWorking`). */
const working = new Map<string, boolean>();
const listeners = new Set<() => void>();

const keyOf = (hostKey: string, terminalId: string) => `${hostKey}/${terminalId}`;

function get(k: string): TerminalReplies {
  return store.get(k) ?? EMPTY;
}

/** The photo files `s` holds (the draft's and its replies'). */
function photoFiles(s: TerminalReplies): Set<string> {
  const files = new Set<string>();
  if (s.photo) {
    files.add(s.photo.uri);
  }
  s.pending.forEach((p) => p.photo && files.add(p.photo.uri));
  return files;
}

function update(k: string, f: (s: TerminalReplies) => TerminalReplies) {
  const before = get(k);
  const after = f(before);
  if (after === before) {
    return;
  }
  if (after.draft === '' && !after.photo && after.pending.length === 0 && after.notice === null) {
    // Nothing left to keep but the credits (which a reset rebuilds).
    store.delete(k);
  } else {
    store.set(k, after);
  }
  // A photo nothing holds any more: its file goes.
  const kept = photoFiles(after);
  photoFiles(before).forEach((uri) => kept.has(uri) || deletePhotoFile(uri));
  listeners.forEach((l) => l());
}

function subscribe(l: () => void) {
  listeners.add(l);
  return () => {
    listeners.delete(l);
  };
}

/** A Terminal's replies (a stable object until they change). */
export function getReplies(hostKey: string, terminalId: string): TerminalReplies {
  return get(keyOf(hostKey, terminalId));
}

export function useReplies(hostKey: string, terminalId: string): TerminalReplies {
  return useSyncExternalStore(subscribe, () => getReplies(hostKey, terminalId));
}

/** The draft of a Terminal's reply. */
export function getDraft(hostKey: string, terminalId: string): string {
  return getReplies(hostKey, terminalId).draft;
}

/** Replaces the draft (typing). An emptied box no longer belongs to a reply. */
export function setDraft(hostKey: string, terminalId: string, text: string) {
  update(keyOf(hostKey, terminalId), (s) =>
    s.draft === text ? s : { ...s, draft: text, draftOf: text === '' && !s.photo ? undefined : s.draftOf },
  );
}

/**
 * Attaches `photo` to the draft (replacing one already there), or removes the draft's photo
 * (`undefined`). A photo prepared before a Forget (`gen`, from `replyGeneration()` when it
 * was picked, is no longer current) is deleted instead.
 */
export function setDraftPhoto(hostKey: string, terminalId: string, photo: PhotoAttachment | undefined, gen?: number) {
  if (gen !== undefined && gen !== generation) {
    if (photo) {
      deletePhotoFile(photo.uri);
    }
    return;
  }
  update(keyOf(hostKey, terminalId), (s) =>
    s.photo === photo ? s : { ...s, photo, draftOf: !photo && s.draft === '' ? undefined : s.draftOf },
  );
}

/** Forgets every draft and reply; outcomes still on their way are dropped (Forget, removal). */
export function clearReplies() {
  generation += 1;
  working.clear();
  if (store.size > 0) {
    const files = new Set<string>();
    store.forEach((s) => photoFiles(s).forEach((uri) => files.add(uri)));
    store.clear();
    files.forEach(deletePhotoFile);
    listeners.forEach((l) => l());
  }
}

/** The Ring generation (tests; a photo being prepared checks it before it is attached). */
export function replyGeneration(): number {
  return generation;
}

/** What a delivery needs: the client and the Host session the user saw. */
export interface ReplyTarget {
  client: RingClient;
  hostKey: string;
  terminalId: string;
  sessionEpoch: number;
  handledCompletionId?: string;
}

/**
 * Starts delivery of reply `key` (new or a retry) with `text` and `photo`; synchronous up to
 * the send. `before` changes the state in the same step (the box taken), so a photo moving
 * from the box to its reply is never without an owner.
 */
function deliver(
  t: ReplyTarget,
  key: string,
  text: string,
  photo: PhotoAttachment | undefined,
  before: (s: TerminalReplies) => TerminalReplies = (s) => s,
) {
  const k = keyOf(t.hostKey, t.terminalId);
  const gen = generation;
  const attempt = ++seq;
  let replyId: string;
  try {
    replyId = t.client.newReplyId();
  } catch (e) {
    replyId = '';
    update(k, (s0) => {
      const s = before(s0);
      const p: PendingReply = { key, text, photo, state: 'sending', attempt };
      const at = s.pending.findIndex((x) => x.key === key);
      const pending = at >= 0 ? s.pending.map((x, i) => (i === at ? p : x)) : [...s.pending, p];
      return { ...s, pending, notice: null };
    });
    finish(gen, k, key, attempt, replyFailureOf(e));
    return;
  }
  update(k, (s0) => {
    const s = before(s0);
    const p: PendingReply = { key, text, photo, state: 'sending', attempt, replyId };
    const at = s.pending.findIndex((x) => x.key === key);
    const pending = at >= 0 ? s.pending.map((x, i) => (i === at ? p : x)) : [...s.pending, p];
    return { ...s, pending, notice: null };
  });
  let sent: Promise<void>;
  try {
    sent = t.client.sendReply(
      t.hostKey,
      t.terminalId,
      text,
      t.sessionEpoch,
      photo ? { b64: photo.b64 } : undefined,
      t.handledCompletionId,
      replyId,
      (p) => progress(gen, k, key, attempt, p),
    );
  } catch (e) {
    sent = Promise.reject(e);
  }
  sent.then(
    () => finish(gen, k, key, attempt, null),
    (e: unknown) => finish(gen, k, key, attempt, replyFailureOf(e)),
  );
}

/** Where attempt `attempt` of reply `key` is now; only while it is that reply's attempt on its way. */
function progress(gen: number, k: string, key: string, attempt: number, p: ReplyProgress) {
  if (gen !== generation) {
    return;
  }
  update(k, (s) => {
    if (p === 'queued') {
      const pending = pendingQueued(s.pending, key, attempt);
      return pending === s.pending ? s : { ...s, pending };
    }
    const at = s.pending.findIndex((x) => x.key === key);
    const r = at >= 0 ? s.pending[at] : undefined;
    if (!r || r.attempt !== attempt || !onItsWay(r) || r.state === 'sending') {
      return s;
    }
    // Being typed now: whether the agent works now says how it was sent.
    const typed = { ...r, state: 'sending' as const, whileWorking: working.get(k) };
    return { ...s, pending: s.pending.map((x, i) => (i === at ? typed : x)) };
  });
}

/**
 * Whether the agent of Terminal `terminalId` works now (the view tells it), for a reply's
 * "sent while it was working" (recorded when it is typed or sent).
 */
export function noteWorking(hostKey: string, terminalId: string, isWorking: boolean | undefined) {
  const k = keyOf(hostKey, terminalId);
  if (isWorking === undefined) {
    working.delete(k);
  } else {
    working.set(k, isWorking);
  }
}

function finish(gen: number, k: string, key: string, attempt: number, f: RingFailure | null) {
  if (gen !== generation) {
    // Forgotten (or removed) meanwhile: nothing of it comes back.
    return;
  }
  update(k, (s) => {
    const p = s.pending.find((x) => x.key === key);
    if (!p || p.attempt !== attempt || !onItsWay(p)) {
      return s;
    }
    // The box is empty (no text, no photo): the reply's text and photo can go back into it.
    const empty = s.draft === '' && !s.photo;
    if (f?.kind === 'invalid-reply') {
      // The phone's own check: nothing went anywhere, so no bubble either.
      const pending = s.pending.filter((x) => x.key !== key);
      const back = empty ? { draft: p.text, photo: p.photo, draftOf: undefined } : {};
      return { ...s, ...back, pending, notice: { failure: f, toTerminal: false } };
    }
    if (f?.kind === 'reply-refused' && f.returned && f.reason === 'cancelled' && empty) {
      // Taken back (Cancel, Edit) with the box empty: it goes, its text and photo go back.
      return { ...s, draft: p.text, photo: p.photo, draftOf: undefined, pending: s.pending.filter((x) => x.key !== key) };
    }
    // Typed: whether the agent works now, unless it was known when it was typed.
    const at = s.pending.findIndex((x) => x.key === key);
    const known =
      f === null && p.whileWorking === undefined && working.has(k)
        ? s.pending.map((x, i) => (i === at ? { ...x, whileWorking: working.get(k) } : x))
        : s.pending;
    // Otherwise taken back (the box holds something else) it stays a not-sent reply, as one
    // that came back: Edit or Try again takes it.
    const pending = pendingOutcome(known, key, attempt, f);
    if (f === null || replyIndeterminate(f)) {
      // Typed, or it may have been: never refilled, never retried by itself.
      return { ...s, pending };
    }
    const stillThere = pending.some((x) => x.key === key);
    // The text (and photo) go back into an empty box, tied to its reply.
    const back = empty && stillThere ? { draft: p.text, photo: p.photo, draftOf: key } : {};
    // A waiting reply the agent never became ready for: the Terminal View is offered.
    const notReady = f.kind === 'reply-refused' && f.returned && f.reason === 'not-ready';
    return { ...s, ...back, pending, notice: notReady ? { failure: f, toTerminal: true, key } : s.notice };
  });
}

/**
 * Send pressed: takes the draft and its photo (nothing when both are empty or already
 * taken). A draft that belongs to a not-sent reply sends as that reply's retry, or, edited,
 * replaces it.
 */
export function sendDraft(t: ReplyTarget): boolean {
  const k = keyOf(t.hostKey, t.terminalId);
  const s = get(k);
  const { draft: text, photo } = s;
  if (text.trim() === '' && !photo) {
    return false;
  }
  const owner = s.draftOf ? s.pending.find((p) => p.key === s.draftOf && p.state === 'not-sent') : undefined;
  const same = !!owner && owner.text === text && owner.photo === photo;
  deliver(t, owner && same ? owner.key : `r${++seq}`, text, photo, (x) => ({
    ...x,
    draft: '',
    photo: undefined,
    draftOf: undefined,
    // Edited: the new reply replaces the old one.
    pending: owner && !same ? x.pending.filter((p) => p.key !== owner.key) : x.pending,
  }));
  return true;
}

/** Try again on a not-sent reply; nothing while it is already on its way. */
export function retryReply(t: ReplyTarget, key: string): boolean {
  const k = keyOf(t.hostKey, t.terminalId);
  const s = get(k);
  const p = s.pending.find((x) => x.key === key);
  if (!p || p.state !== 'not-sent') {
    return false;
  }
  // Its text and photo in the box are this reply's: they go with it.
  const mine = s.draftOf === key;
  deliver(t, key, p.text, p.photo, (x) =>
    mine
      ? {
          ...x,
          draft: x.draft === p.text ? '' : x.draft,
          photo: x.photo === p.photo ? undefined : x.photo,
          draftOf: undefined,
        }
      : x,
  );
  return true;
}

/**
 * Cancel on a reply the computer holds: asks it to take the reply back. Its delivery then
 * ends `cancelled`, and the reply's text and photo go back into the box. A reply already
 * being typed (or with an outcome) stays as it is. False when it is not held.
 */
export function cancelReply(client: RingClient, hostKey: string, terminalId: string, key: string): boolean {
  const p = get(keyOf(hostKey, terminalId)).pending.find((x) => x.key === key);
  if (!p || p.state !== 'queued' || !p.replyId) {
    return false;
  }
  // The outcome comes through the reply's delivery; a failed cancel leaves it waiting.
  client.cancelReply(hostKey, terminalId, p.replyId).catch(() => {});
  return true;
}

/**
 * Edit: the reply's text goes into the box, and the reply goes. A not-sent reply's photo
 * goes back too (when the box has none); an unknown outcome's does not (it may have been
 * sent): it is deleted with the reply. A reply the computer holds is cancelled first
 * (`client`): it goes back into the box once it was taken back.
 */
export function editReply(hostKey: string, terminalId: string, key: string, client?: RingClient) {
  const held = get(keyOf(hostKey, terminalId)).pending.find((x) => x.key === key);
  if (held?.state === 'queued') {
    if (client) {
      cancelReply(client, hostKey, terminalId, key);
    }
    return;
  }
  update(keyOf(hostKey, terminalId), (s) => {
    const p = s.pending.find((x) => x.key === key);
    if (!p) {
      return s;
    }
    const pending = s.pending.filter((x) => x.key !== key);
    const photo = s.photo ?? (p.state === 'not-sent' ? p.photo : undefined);
    // Joined to a reply that came back: its text is in the box too, so its row goes as well.
    const joined = s.pending.some((x) => x.key === s.draftOf && x.state === 'not-sent') ? s.draftOf : undefined;
    // A notice about this reply goes with it.
    const notice = s.notice?.key === key ? null : s.notice;
    if (s.draftOf === key || s.draft === p.text) {
      return { ...s, pending, photo, notice, draftOf: undefined };
    }
    const draft = s.draft === '' ? p.text : p.text === '' ? s.draft : `${s.draft}\n${p.text}`;
    return {
      ...s,
      pending: pending.filter((x) => x.key !== joined),
      photo,
      draft,
      notice: joined !== undefined && notice?.key === joined ? null : notice,
      draftOf: undefined,
    };
  });
}

/** The conversation's events, for the replies waiting to show in it. */
export function noteChat(hostKey: string, terminalId: string, e: ChatEvent) {
  const k = keyOf(hostKey, terminalId);
  if (e.kind === 'reset') {
    update(k, (s) => {
      const counted = new Set(e.entries.map((x) => x.id));
      return { ...s, counted, pending: pendingReset(s.pending, e.entries) };
    });
  } else if (e.kind === 'append') {
    update(k, (s) => {
      const fresh = e.entries.filter((x) => !s.counted.has(x.id));
      if (fresh.length === 0) {
        return s;
      }
      const counted = new Set(s.counted);
      fresh.forEach((x) => counted.add(x.id));
      // A message the Host typed for an agent, or an uncertain one, is never this phone's.
      const users = fresh.filter((x) => personMessage(x.item)).length;
      return { ...s, counted, pending: users > 0 ? pendingAppend(s.pending, users) : s.pending };
    });
  }
}
