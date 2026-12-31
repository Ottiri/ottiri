import { File, Paths } from 'expo-file-system';

export type Grouping = 'host' | 'project';

const file = () => new File(Paths.document, 'terminal-list.json');

/** How this phone groups the sessions. A damaged or missing file: by Host. */
export function loadGrouping(): Grouping {
  try {
    if (file().exists) {
      const value: unknown = JSON.parse(file().textSync());
      if (value !== null && typeof value === 'object' && 'groupBy' in value && value.groupBy === 'project') return 'project';
    }
  } catch {
    // Only a view: the usual one is right.
  }
  return 'host';
}

export function saveGrouping(groupBy: Grouping): void {
  try {
    file().write(JSON.stringify({ groupBy }));
  } catch {
    // It holds until the app is closed.
  }
}
