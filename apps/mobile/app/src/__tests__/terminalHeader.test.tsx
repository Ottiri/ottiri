import { render, screen, within } from '@testing-library/react-native';
import { StyleSheet, Text } from 'react-native';
import { strings } from '../strings';
import { palettes } from '../theme/palette';
import { TerminalHeader, TerminalTitle } from '../ui/TerminalHeader';
import { terminal } from '../../test/fixtures';

it('keeps the Agent Status on its own line, in its Inbox colour, whatever the Project name', () => {
  const t = terminal('t1', { agentStatus: 'needs-you', roleName: 'Reviewer', projectName: 'a-very-long-project-name-that-fills-the-line' });
  render(<TerminalHeader terminal={t} host="studio" />);
  const place = screen.getByTestId('terminal-header-place');
  expect(place.props.children).toBe(`${strings.agentName.claude} · Reviewer · a-very-long-project-name-that-fills-the-line · studio`);
  expect(place.props.numberOfLines).toBe(1);
  expect(place.props.ellipsizeMode).toBe('middle');
  const status = screen.getByTestId('terminal-header-status');
  expect(status.props.children).toBe(strings.agent['needs-you']);
  expect(status.props.numberOfLines).toBeUndefined();
  expect(StyleSheet.flatten(status.props.style).color).toBe(palettes.light.attention);
  expect(within(place).queryByTestId('terminal-header-status')).toBeNull();
  expect(screen.getByLabelText(strings.terminalName.rowA11y(
    'title t1',
    `${strings.agentName.claude}, Reviewer`, 'a-very-long-project-name-that-fills-the-line', 'studio', strings.agent['needs-you']))).toBeTruthy();
});

it('keeps both ends of a long session title and exposes the full text', () => {
  const title = 'Check the release candidate on the Windows laptop';
  render(<TerminalTitle>{title}</TerminalTitle>);
  expect(screen.getByRole('header', { name: title }).props).toMatchObject({ numberOfLines: 1, ellipsizeMode: 'middle' });
});

it('a child badge stays its own accessibility element', () => {
  render(<TerminalHeader terminal={terminal('t1')} host="h"><Text>Permissions skipped</Text></TerminalHeader>);
  expect(screen.getByTestId('terminal-header').props.accessible).toBeUndefined();
  expect(screen.getByText('Permissions skipped')).toBeTruthy();
  expect(screen.getByTestId('terminal-header-place').props.accessibilityLabel)
    .toBe(strings.terminalName.rowA11y('title t1', strings.agentName.claude, 'p', 'h', strings.agent.working));
  expect(screen.getByTestId('terminal-header-status').props.accessible).toBe(false);
});
