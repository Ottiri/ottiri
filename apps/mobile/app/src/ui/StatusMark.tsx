import { useEffect, useState } from 'react';
import { AccessibilityInfo, ActivityIndicator, StyleSheet, View } from 'react-native';
import { useAppearance } from '../theme/AppearanceProvider';
import { toneColors, type Tone } from './hostStatus';

/** The system's Reduce Motion setting, followed while mounted. */
function useReduceMotion(): boolean {
  const [reduce, setReduce] = useState(false);
  useEffect(() => {
    let live = true;
    void AccessibilityInfo.isReduceMotionEnabled().then((v) => { if (live) setReduce(v); }).catch(() => {});
    const sub = AccessibilityInfo.addEventListener('reduceMotionChanged', setReduce);
    return () => { live = false; sub.remove(); };
  }, []);
  return reduce;
}

/**
 * The mark before a Host's status. A Host that is connecting (tone `busy`) gets a turning
 * ring; any other tone gets a dot where the list uses dots (`dot`), otherwise nothing. The
 * status text beside it says the same, so the mark is hidden from screen readers. With Reduce
 * Motion the ring is an open ring that does not turn.
 */
export function StatusMark({ tone, dot = false, color, testID }: { tone: Tone; dot?: boolean; color?: string; testID?: string }) {
  const { palette } = useAppearance();
  const c = color ?? toneColors(palette)[tone];
  const reduce = useReduceMotion();
  if (tone === 'busy') {
    return (
      <View style={styles.box} accessible={false} accessibilityElementsHidden importantForAccessibility="no-hide-descendants">
        {reduce
          ? <View testID={testID} style={[styles.still, { borderColor: c }]} />
          : <ActivityIndicator testID={testID} size="small" color={c} style={styles.ring} />}
      </View>
    );
  }
  return dot ? <View accessible={false} style={[styles.dot, { backgroundColor: c }]} /> : null;
}

const styles = StyleSheet.create({
  // The small system indicator is 20 pt; scaled to sit beside 12–17 pt text.
  box: { width: 14, height: 14, alignItems: 'center', justifyContent: 'center' },
  ring: { transform: [{ scale: 0.7 }] },
  still: { width: 12, height: 12, borderRadius: 6, borderWidth: 1.5, borderTopColor: 'transparent' },
  dot: { width: 8, height: 8, borderRadius: 4 },
});
