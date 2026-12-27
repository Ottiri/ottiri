import type { Host, HostFeatures, HostSession, Member, Presence, Snapshot, Terminal } from '../src/ring/types';

/** A Host's Ottiri that supports everything this app uses. */
export const allFeatures: HostFeatures = {
  chatView: true,
  terminalView: true,
  newChat: true,
  relaunch: true,
  promptButtons: true,
  reply: true,
  pastSessions: true,
  photo: true,
  atomicResume: true,
  push: true,
  rename: true,
  rights: true,
  rightsEdit: true,
  stop: true,
};

/** `allFeatures` with `off` turned off. */
export function featuresWithout(...off: (keyof HostFeatures)[]): HostFeatures {
  const f = { ...allFeatures };
  for (const k of off) {
    f[k] = false;
  }
  return f;
}

export function member(name: string, presence: Presence, role: Member['role'] = 'daemon'): Member {
  return { signKey: `key-${name}`, name, role, presence, isMe: false };
}

export function terminal(id: string, over: Partial<Terminal> = {}): Terminal {
  return {
    id,
    agent: 'claude',
    cwd: '/home/dev/p',
    title: `title ${id}`,
    projectName: 'p',
    agentStatus: 'working',
    statusAtMs: 1,
    unread: false,
    createdAtMs: 0,
    ...over,
  };
}

export function host(
  name: string,
  presence: Presence,
  session: HostSession,
  terminals: Terminal[] = [],
  over: Partial<Host> = {},
): Host {
  return { member: member(name, presence), session, terminals, sessionEpoch: 1, stale: false, features: allFeatures, ...over };
}

export function snap(hosts: Host[], over: Partial<Snapshot> = {}): Snapshot {
  return {
    link: { kind: 'connected', limited: false },
    me: { signKey: 'me-key', name: 'Pixel', role: 'mobile', presence: { kind: 'online' }, isMe: true },
    members: [],
    hosts,
    rosterVersion: 4,
    ...over,
  };
}
