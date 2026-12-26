import { useFocusEffect } from 'expo-router';
import { useCallback, useRef, useState } from 'react';
import { Dimensions, Keyboard, Platform, type KeyboardEvent, type View } from 'react-native';

// Android may resize the scene or the keyboard may overlay it edge-to-edge. Measure the
// unpadded viewport on keyboard and layout changes so we only subtract the remaining overlap.
export function useKeyboardOverlap() {
  const viewport = useRef<View>(null);
  const [viewportBottom, setViewportBottom] = useState(0);
  const [keyboardTop, setKeyboardTop] = useState<number>();
  const measureViewport = useCallback(() => {
    viewport.current?.measureInWindow((_x, y, _w, height) => setViewportBottom(y + height));
  }, []);
  useFocusEffect(useCallback(() => {
    const update = ({ endCoordinates: { screenY, height } }: KeyboardEvent) => {
      measureViewport();
      if (Platform.OS === 'ios') {
        // A floating keyboard shouldn't shrink the list to its top edge. A zero
        // origin can also mean Prefer Cross-Fade Transitions is enabled.
        const bottom = Dimensions.get('window').height;
        const top = screenY > 0 ? screenY : bottom - height;
        setKeyboardTop(height > 0 && top > 0 && top + height >= bottom - 1 ? top : undefined);
      } else {
        setKeyboardTop(screenY);
      }
    };
    const show = Keyboard.addListener('keyboardDidShow', update);
    const frame = Platform.OS === 'ios' ? Keyboard.addListener('keyboardDidChangeFrame', update) : undefined;
    const hide = Keyboard.addListener('keyboardDidHide', () => setKeyboardTop(undefined));
    return () => { show.remove(); hide.remove(); frame?.remove(); setKeyboardTop(undefined); };
  }, [measureViewport]));
  const overlap = keyboardTop === undefined ? 0 : Math.max(0, viewportBottom - keyboardTop);
  // Android may have already resized the entire viewport. The keyboard is
  // still visible in that case, even when there is no overlap left to pad.
  return { viewport, measureViewport, overlap, keyboardVisible: keyboardTop !== undefined };
}
