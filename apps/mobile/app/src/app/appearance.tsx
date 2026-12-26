import { useChatPreferences } from '../theme/ChatPreferencesProvider';
import { useEffect } from 'react';
import { AccessibilityInfo, Platform, Pressable, ScrollView, View } from 'react-native';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance, type AppearancePreference } from '../theme/AppearanceProvider';
import { palettes } from '../theme/palette';
import { ThemedSwitch, ThemedText, minimumTarget } from '../ui/ThemedControls';
import { useBottomInset } from '../ui/useBottomInset';

const choices: AppearancePreference[] = ['system', 'light', 'dark'];

export default function AppearanceScreen() {
  const { preference, palette, saving, error, change } = useAppearance();
  const lock = useAppLock();
  const chat = useChatPreferences();
  const bottom = useBottomInset();
  const a = strings.appearance;
  useEffect(() => {
    // iOS does not implement accessibilityLiveRegion; never announce hidden lock content.
    if (Platform.OS === 'ios' && error && !lock.locked) {
      AccessibilityInfo.announceForAccessibility(error === 'load' ? a.loadFailed : a.saveFailed);
    }
  }, [error, lock.locked, a]);
  return <ScrollView style={{ flex: 1, backgroundColor: palette.bg }} contentContainerStyle={[{ padding: 16, gap: 16 }, bottom]}>
    <ThemedText accessibilityRole="header" style={{ fontSize: 13, fontWeight: '600', color: palette.text2 }}>
      {a.theme}
    </ThemedText>
    <View accessibilityRole="radiogroup" accessibilityLabel={a.theme} style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 10 }}>
      {choices.map((choice) => {
        const selected = preference === choice;
        return <Pressable
          key={choice} testID={`appearance-${choice}`} accessibilityRole="radio"
          accessibilityLabel={a[choice]} accessibilityState={{ checked: selected, disabled: saving || lock.locked }}
          disabled={saving || lock.locked}
          onPress={() => { if (!lock.isLocked()) void change(choice); }}
          style={({ pressed }) => ({ flexGrow: 1, flexBasis: 96, minWidth: minimumTarget(), minHeight: 112,
            padding: 12, borderRadius: 14, borderWidth: 2, borderColor: selected ? palette.accentText : palette.text2,
            backgroundColor: pressed ? palette.surface2 : palette.surface, alignItems: 'center', justifyContent: 'center', gap: 8 })}
        >
          {/* A small preview: each half is a page with a line of its own text colour, so the
              swatch of the current theme still shows against the card. */}
          <View testID={`appearance-swatch-${choice}`} accessible={false} importantForAccessibility="no-hide-descendants"
            style={{ width: 44, height: 30, borderRadius: 6, overflow: 'hidden', flexDirection: 'row', borderWidth: 2, borderColor: palette.text2 }}>
            {[choice === 'dark' ? 'dark' : 'light', choice === 'light' ? 'light' : 'dark'].map((m, i) => (
              <View key={i} style={{ flex: 1, backgroundColor: palettes[m as 'light' | 'dark'].bg, justifyContent: 'center', paddingHorizontal: 3, gap: 3 }}>
                <View style={{ height: 3, borderRadius: 2, backgroundColor: palettes[m as 'light' | 'dark'].text }} />
                <View style={{ height: 3, width: '60%', borderRadius: 2, backgroundColor: palettes[m as 'light' | 'dark'].accent }} />
              </View>
            ))}
          </View>
          <ThemedText style={{ fontSize: 16, fontWeight: '600', textAlign: 'center' }}>{a[choice]}</ThemedText>
        </Pressable>;
      })}
    </View>
    <ThemedText style={{ color: palette.text2 }}>{a.systemHint}</ThemedText>
    {error ? <ThemedText testID="appearance-error" accessibilityRole="alert" accessibilityLiveRegion="polite"
      style={{ color: palette.danger }}>{error === 'load' ? a.loadFailed : a.saveFailed}</ThemedText> : null}
    <ThemedText accessibilityRole="header" style={{ fontWeight: '600' }}>{a.chatFormatting}</ThemedText>
    {(['wrapCode', 'expandTools'] as const).map(key => <View key={key} style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 16 }}>
      <ThemedText style={{ flex: 1 }}>{a[key]}</ThemedText>
      <ThemedSwitch testID={`appearance-${key}`} accessibilityLabel={a[key]}
        value={chat.preferences[key]} disabled={chat.saving || lock.locked}
        onValueChange={value => { if (!lock.isLocked()) void chat.change({ ...chat.preferences, [key]: value }); }} />
    </View>)}
    {chat.error ? <ThemedText accessibilityRole="alert" style={{ color: palette.danger }}>{a.chatFormattingFailed}</ThemedText> : null}
    <ThemedText style={{ color: palette.text2 }}>{a.textSizeHint}</ThemedText>
  </ScrollView>;
}
