import { act, render, screen } from '@testing-library/react-native';
import { AccessibilityInfo, ActivityIndicator } from 'react-native';
import { StatusMark } from '../ui/StatusMark';

const hidden = { includeHiddenElements: true };

describe('StatusMark', () => {
  afterEach(() => jest.restoreAllMocks());

  it('busy: a turning ring; other tones: a dot only where asked', async () => {
    jest.spyOn(AccessibilityInfo, 'isReduceMotionEnabled').mockResolvedValue(false);
    render(<StatusMark tone="busy" testID="m" />);
    await act(async () => {});
    expect(screen.getByTestId('m', hidden).type).toBe('ActivityIndicator');
    screen.rerender(<StatusMark tone="ok" testID="m" />);
    expect(screen.toJSON()).toBeNull();
    screen.rerender(<StatusMark tone="ok" dot testID="m" />);
    expect(screen.toJSON()).not.toBeNull();
    expect(screen.UNSAFE_queryByType(ActivityIndicator)).toBeNull();
  });

  it('Reduce Motion: an open ring that does not turn, at start and when the setting changes', async () => {
    let changed: (v: boolean) => void = () => {};
    jest.spyOn(AccessibilityInfo, 'isReduceMotionEnabled').mockResolvedValue(true);
    jest.spyOn(AccessibilityInfo, 'addEventListener').mockImplementation(((_: string, f: (v: boolean) => void) => {
      changed = f;
      return { remove: () => {} };
    }) as never);
    render(<StatusMark tone="busy" testID="m" />);
    await act(async () => {});
    expect(screen.getByTestId('m', hidden)).toBeTruthy();
    expect(screen.UNSAFE_queryByType(ActivityIndicator)).toBeNull();
    act(() => changed(false));
    expect(screen.UNSAFE_getByType(ActivityIndicator)).toBeTruthy();
    act(() => changed(true));
    expect(screen.UNSAFE_queryByType(ActivityIndicator)).toBeNull();
  });
});
