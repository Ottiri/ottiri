import { act, fireEvent, render, screen } from '@testing-library/react-native';
import * as Clipboard from 'expo-clipboard';
import { Linking } from 'react-native';
import { Markdown, actionableLink } from '../ui/Markdown';
import { markdownPreview, parseMarkdown } from '../ui/markdownSubset';
import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { appearanceFiles as fs } from '../../test/mocks/appearanceFileSystem';

jest.mock('expo-clipboard', () => ({ setStringAsync: jest.fn(async () => {}) }));

it('renders a horizontally scrollable table with inline formatting and literal HTML', () => {
  render(<Markdown text={'| Name | Result |\n| :--- | ---: |\n| **Tests** | `pass` |\n\n<b>literal</b>'} />);
  expect(screen.getByTestId('markdown-table').props.horizontal).toBe(true);
  expect(screen.getByText('Tests')).toBeTruthy();
  expect(screen.getByText('pass')).toBeTruthy();
  expect(screen.getByText('<b>literal</b>')).toBeTruthy();
});

it('keeps escaped and inline-code pipes inside table cells', () => {
  const table = parseMarkdown('| Name | Value |\n| --- | --- |\n| a\\|b | `x|y` |')[0];
  expect(table).toMatchObject({ kind: 'table', rows: [[[{ kind: 'text', text: 'a|b' }], [{ kind: 'code', text: 'x|y' }]]] });
});

it('renders task lists as read-only checked and unchecked items', () => {
  render(<Markdown text={'- [x] Done\n- [ ] Next'} />);
  expect(screen.getByLabelText('Checked')).toBeTruthy();
  expect(screen.getByLabelText('Unchecked')).toBeTruthy();
  expect(screen.getByText('Done')).toBeTruthy();
  expect(screen.getByText('Next')).toBeTruthy();
  expect(screen.queryByRole('checkbox')).toBeNull();
});

it.each(['javascript:alert(1)', 'data:text/html,hi', 'file:///private/key', 'intent://app', 'https://user:password@example.com', 'https://example.com/\npath', '//example.com'])('never activates unsafe link %s', url => {
  expect(actionableLink(url)).toBe(false);
});
it.each(['https://example.com/docs', 'http://localhost:8080', 'mailto:dev@example.com'])('allows explicit safe link %s', url => {
  expect(actionableLink(url)).toBe(true);
});

it('opens a safe link and leaves an unsafe link as text', async () => {
  const open = jest.spyOn(Linking, 'openURL').mockResolvedValue(true);
  render(<Markdown text={'[Docs](https://example.com) [Private](file:///secret)'} />);
  await act(async () => fireEvent.press(screen.getByRole('link')));
  expect(open).toHaveBeenCalledWith('https://example.com');
  expect(screen.getAllByRole('link')).toHaveLength(1);
});

it('copies fenced code only on request and consumes the persisted wrapping choice', async () => {
  fs.data.set('document/chat-preferences.json', JSON.stringify({ preferences: { wrapCode: true, expandTools: false } }));
  render(<ChatPreferencesProvider><Markdown text={'```ts\nconst n = 1;\n```'} /></ChatPreferencesProvider>);
  expect(screen.getByTestId('code-wrapped')).toBeTruthy();
  expect(screen.queryByTestId('code-horizontal')).toBeNull();
  expect(Clipboard.setStringAsync).not.toHaveBeenCalled();
  await act(async () => fireEvent.press(screen.getByText('Copy')));
  expect(Clipboard.setStringAsync).toHaveBeenCalledWith('const n = 1;');
  expect(screen.getByText('Copied')).toBeTruthy();
});

it('reports copy failure and supports a retry', async () => {
  jest.mocked(Clipboard.setStringAsync).mockRejectedValueOnce(new Error('offline'));
  render(<Markdown text={'```\nx\n```'} />);
  await act(async () => fireEvent.press(screen.getByText('Copy')));
  expect(screen.getByText('Copy failed · Retry')).toBeTruthy();
  await act(async () => fireEvent.press(screen.getByText('Copy failed · Retry')));
  expect(screen.getByText('Copied')).toBeTruthy();
});

it('strips preview Markdown without losing code, tasks or table contents', () => {
  expect(markdownPreview('## **Done**\n- [x] `npm test`\n> Passed\n\n---')).toBe('Done npm test Passed');
});
