// The notification templates the Rust core formats when a push opens: one source for
// every user-visible string (strings.ts), written into the push snapshot at enrollment.
import Constants from 'expo-constants';
import { strings } from '../strings';
import type { PushTexts } from '../ring/types';

/** The app's display name from the app config (`name` in app.json). */
export function appName(): string {
  return Constants.expoConfig?.name ?? '';
}

export function pushTexts(name: string = appName()): PushTexts {
  const p = strings.push;
  return {
    needsYou: p.needsYou,
    finished: p.finished,
    body: p.body,
    bodyWithTitle: p.bodyWithTitle,
    moreNeedYou: p.moreNeedYou,
    more: p.more,
    publicTitle: p.publicTitle(name),
    publicBody: p.publicBody,
    dropped: p.dropped,
    channelNeedsYou: p.channelNeedsYou,
    channelFinished: p.channelFinished,
    asksAccess: p.asksAccess,
    channelAsksAccess: p.channelAsksAccess,
    agentClaude: strings.agentName.claude,
    agentCodex: strings.agentName.codex,
  };
}
