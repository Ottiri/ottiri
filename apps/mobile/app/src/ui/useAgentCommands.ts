// What completes a reply that starts with "/": the skills and own commands of the agent, asked
// from its computer when the first sign is typed.
import { useEffect, useState } from 'react';
import { useRing } from '../ring/context';
import type { AgentCommand, Host } from '../ring/types';
import { beginsCommand, completions } from './chat';

const NONE: AgentCommand[] = [];

export function useAgentCommands(hostKey: string, id: string, host: Host | undefined, draft: string): AgentCommand[] {
  const { client } = useRing();
  const [list, setList] = useState<AgentCommand[]>(NONE);
  const wanted = !!host?.features?.commands && host.session.kind === 'ready' && beginsCommand(draft);
  useEffect(() => {
    if (!wanted) {
      return undefined;
    }
    let mine = true;
    client.agentCommands(hostKey, id).then(
      (l) => {
        if (mine) {
          setList(l);
        }
      },
      // Without a list the command is typed in full.
      () => undefined,
    );
    return () => {
      mine = false;
    };
  }, [client, hostKey, id, wanted]);
  return wanted ? completions(list, draft) : NONE;
}
