import { useState } from 'react';
import { useRing } from '../ring/context';
import type { AgentRole, Host, Project, Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { projectError, ProjectPicker } from './ProjectPicker';

/** The first sentence of what a role does: all of it is written for the agent. */
function summary(purpose: string): string | undefined {
  const line = purpose.split('\n')[0];
  return /^.*?[.!?](?=\s|$)/.exec(line)?.[0] ?? (line || undefined);
}

/** The role that runs a Project (ottiri-protocol `roles::MANAGER`). */
const MANAGER = 'manager';

/** The roles an agent can get: only one in a Project can be a project manager. */
export function givable(roles: readonly AgentRole[], manager: Project | undefined): readonly AgentRole[] {
  return manager ? roles : roles.filter((r) => r.id !== MANAGER);
}

/** No role and every role, to choose one from. */
export function RolePicker({ roles: all, manager, selected, busy, error, onPick, onCancel }: {
  roles: readonly AgentRole[];
  /** The Project that the agent can be the project manager of. */
  manager?: Project;
  /** An id, empty for none. */
  selected: string;
  busy?: boolean;
  error?: string | null;
  onPick: (id: string) => void;
  onCancel: () => void;
}) {
  const roles = givable(all, manager);
  const detail = (r: AgentRole) => (r.id === MANAGER && !manager?.communicates ? strings.role.managerNeeds : summary(r.purpose));
  const options = [{ id: '', name: strings.role.none }, ...roles.map((r) => ({ id: r.id, name: r.name, detail: detail(r) }))];
  return (
    <ProjectPicker title={strings.role.title} icon="agent" options={options} selected={selected} busy={busy} error={error}
      onPick={onPick} onCancel={onCancel} />
  );
}

/** The Project that an agent on `host` can be the project manager of. */
export function managerOf(host: Host | undefined, projects: readonly Project[] | undefined, project: string | undefined): Project | undefined {
  return host?.features?.manager ? projects?.find((p) => p.id === project && p.changeable) : undefined;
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
    <RolePicker roles={snapshot.roles ?? []} manager={managerOf(host, snapshot.projects, terminal.project)} selected={terminal.role ?? ''} busy={busy} error={error}
      onPick={(id) => void give(id)} onCancel={onCancel} />
  );
}
