import { terminal } from '../../test/fixtures';
import { lastLineText } from '../ui/inbox';
import { terminalName } from '../ui/terminalName';
import { strings } from '../strings';

describe('terminalName', () => {
  it('custom then automatic then agent/Project fallback', () => {
    const t = terminal('t', { customTitle: 'Release notes 📝', title: 'Automatic' });
    expect(terminalName(t)).toBe('Release notes 📝');
    expect(terminalName({ ...t, title: 'Latest automatic' })).toBe('Release notes 📝');
    expect(terminalName({ ...t, customTitle: undefined, title: 'Latest automatic' })).toBe('Latest automatic');
    expect(terminalName({ ...t, customTitle: undefined, title: undefined })).toBe(strings.terminal.title(strings.agentName.claude, 'p'));
  });

  it('name does not replace the message preview or automatic preview fallback', () => {
    const t = terminal('t', { customTitle: 'Shared name', title: 'Automatic', lastLine: { from: 'agent', text: 'Actual message' } });
    expect(lastLineText(t)).toBe('Actual message');
    expect(lastLineText({ ...t, lastLine: undefined })).toBe('Automatic');
  });
});
