import { useSafeAreaInsets } from 'react-native-safe-area-context';

/**
 * Bottom padding for a screen's scrolling content: `base` plus the system inset (Android's
 * gesture bar draws over the app edge to edge, iOS's home indicator), so the last item can
 * scroll clear of it.
 */
export function useBottomInset(base = 16): { paddingBottom: number } {
  return { paddingBottom: base + useSafeAreaInsets().bottom };
}
