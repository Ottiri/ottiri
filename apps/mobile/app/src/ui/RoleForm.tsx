import { useState } from 'react';
import { useRing } from '../ring/context';
import type { AgentRole, Host, Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { projectError, ProjectPicker } from './ProjectPicker';

/** The first sentence of what a role does: all of it is written for the agent. */
function summary(purpose: string): string | undefined {
  const line = purpose.split('\n')[0];
  return /^.*?[.!?](?=\s|$)/.exec(line)?.[0] ?? (line || undefined);
}

/** No role and every role, to choose one from. */
export function RolePicker({ roles, selected, busy, error, onPick, onCancel }: {
  roles: readonly AgentRole[];
  /** An id, empty for none. */
  selected: string;
  busy?: boolean;
  error?: string | null;
  onPick: (id: string) => void;
  onCancel: () => void;
}) {
  const options = [{ id: '', name: strings.role.none }, ...roles.map((r) => ({ id: r.id, name: r.name, detail: summary(r.purpose) }))];
  return (
    <ProjectPicker title={strings.role.title} icon="agent" options={options} selected={selected} busy={busy} error={error}
      onPick={onPick} onCancel={onCancel} />
  );
}

/** "Role" in the Terminal actions sheet. */
export function RoleForm({ host, terminal, onDone, onCancel }: { host: Host; terminal: Terminal; onDone: () => void; onCancel: () => void }) {
  const { client, snapshot } = useRing();
  const { isLocked } = useAppLock();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const give = async (role: string) => {
    if (busy || isLocked()) return;
    setBusy(true);
    setError(null);
    try {
      await client.setRole(host.member.signKey, terminal.id, role, host.sessionEpoch ?? 0);
      onDone();
    } catch (e) {
      setError(projectError(e, host.member.name, strings.role.oldHost));
      setBusy(false);
    }
  };
  return (
    <RolePicker roles={snapshot.roles ?? []} selected={terminal.role ?? ''} busy={busy} error={error}
      onPick={(id) => void give(id)} onCancel={onCancel} />
  );
}
