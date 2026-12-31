import type { ReactNode } from 'react';
import { Modal, Pressable, ScrollView, StyleSheet, useWindowDimensions } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { useKeyboardHeight } from './useKeyboardHeight';

/** A sheet at the bottom of the screen, above the keyboard. The App lock closes it. */
export function BottomSheet({ testID, onClose, children }: { testID: string; onClose: () => void; children: ReactNode }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { locked } = useAppLock();
  const { bottom } = useSafeAreaInsets();
  const { height } = useWindowDimensions();
  const keyboard = useKeyboardHeight();
  return (
    <Modal visible={!locked} transparent animationType="fade" onRequestClose={onClose} statusBarTranslucent navigationBarTranslucent>
      <Pressable testID={`${testID}-close`} accessibilityRole="button" accessibilityLabel={strings.project.cancel} style={styles.scrim} onPress={onClose} />
      <ScrollView testID={testID} accessibilityViewIsModal keyboardShouldPersistTaps="handled"
        style={[styles.sheet, { maxHeight: height * 0.85 - keyboard, marginBottom: keyboard }]}
        contentContainerStyle={[styles.content, { paddingBottom: 16 + (keyboard > 0 ? 0 : bottom) }]}>
        {children}
      </ScrollView>
    </Modal>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  scrim: { flex: 1, backgroundColor: palette.scrim },
  sheet: { flexGrow: 0, backgroundColor: palette.surface, borderTopLeftRadius: 18, borderTopRightRadius: 18 },
  content: { padding: 16, gap: 10 },
});
