import { act, fireEvent, render, screen } from '@testing-library/react-native';
import { Image, Platform } from 'react-native';
import { unstable_getMaterialSymbolSourceAsync } from 'expo-symbols';
import { NavigationIcon } from '../ui/NavigationIcon';

jest.mock('expo-symbols', () => ({ SymbolView: () => null, unstable_getMaterialSymbolSourceAsync: jest.fn() }));

it('uses a fixed-size Android image and reuses it when the theme changes', async () => {
  const platform = Platform.OS;
  try {
    Platform.OS = 'android';
    const renderGlyph = jest.mocked(unstable_getMaterialSymbolSourceAsync);
    renderGlyph.mockResolvedValue({ uri: 'file:///inbox.png' });
    const name = { ios: 'tray', android: 'inbox' } as const;
    const { rerender } = render(<NavigationIcon name={name} size={22} tintColor="#123456" />);
    await act(async () => {});
    expect(renderGlyph).toHaveBeenCalledWith('inbox', 22, '#000000');
    rerender(<NavigationIcon name={name} size={22} tintColor="#654321" />);
    expect(renderGlyph).toHaveBeenCalledTimes(1);
    expect(screen.UNSAFE_getByType(Image).props).toMatchObject({
      accessible: false, source: { uri: 'file:///inbox.png' },
      style: { width: 22, height: 22, tintColor: '#654321' },
    });
    fireEvent(screen.UNSAFE_getByType(Image), 'error');
    expect(screen.UNSAFE_queryByType(Image)).toBeNull();
    screen.unmount();
    render(<NavigationIcon name={name} size={22} tintColor="#123456" />);
    await act(async () => {});
    expect(renderGlyph).toHaveBeenCalledTimes(2);
  } finally {
    Platform.OS = platform;
  }
});
