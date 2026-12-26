// How much of the screen the soft keyboard covers, for screens that lay out above it (the
// Terminal View's key bar, the Chat View's composer).
import { useEffect, useState } from 'react';
import { Dimensions, Keyboard, Platform, type KeyboardEvent } from 'react-native';

/** How much of the screen the soft keyboard covers, in dp (0 when hidden). */
export function useKeyboardHeight({ trackIOSFrameChanges = false }: { trackIOSFrameChanges?: boolean } = {}): number {
  const [height, setHeight] = useState(0);
  useEffect(() => {
    const trackFrame = Platform.OS === 'ios' && trackIOSFrameChanges;
    const update = ({ endCoordinates: { screenY, height } }: KeyboardEvent) => {
      const windowHeight = Dimensions.get('window').height;
      const below = windowHeight - screenY;
      if (trackFrame) {
        // Prefer Cross-Fade Transitions can report a zero origin. Use a usable keyboard
        // height instead of moving the form by the entire window height.
        // A detached keyboard does not cover the bottom edge. Allow one point for rounding.
        const overlap = screenY <= 0 ? height : below <= height + 1 ? below : 0;
        setHeight(height > 0 && overlap > 0 && overlap < windowHeight ? overlap : 0);
      } else {
        // From its top edge: its reported height leaves out the navigation bar under it.
        setHeight(below > 0 ? below : height);
      }
    };
    const show = Keyboard.addListener('keyboardDidShow', update);
    const hide = Keyboard.addListener('keyboardDidHide', () => setHeight(0));
    const frame = trackFrame ? Keyboard.addListener('keyboardDidChangeFrame', update) : undefined;
    return () => {
      show.remove();
      hide.remove();
      frame?.remove();
    };
  }, [trackIOSFrameChanges]);
  return height;
}
