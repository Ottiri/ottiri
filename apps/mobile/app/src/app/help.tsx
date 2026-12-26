import { useRouter } from 'expo-router';
import { ScrollView } from 'react-native';
import { usePush } from '../push/PushProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import { ThemedButton, ThemedText as Text } from '../ui/ThemedControls';
import { useBottomInset } from '../ui/useBottomInset';

export default function Help() {
  const { palette } = useAppearance();
  const router = useRouter();
  const bottom = useBottomInset();
  const push = usePush();
  const h = strings.help;
  const heading = { fontSize: 18, fontWeight: '600' } as const;
  return <ScrollView style={{ backgroundColor: palette.bg }} contentContainerStyle={[{ padding: 20, gap: 16 }, bottom]}>
    <Text accessibilityRole="header" style={heading}>{h.hostOffline}</Text>
    <Text testID="help-host-offline">{h.hostOfflineBody}</Text>
    <Text accessibilityRole="header" style={heading}>{h.relay}</Text>
    <Text>{h.relayBody}</Text>
    <ThemedButton title={h.devices} variant="secondary" onPress={() => router.push('/devices')} />
    <Text accessibilityRole="header" style={heading}>{h.needsInput}</Text>
    <Text>{h.needsInputBody}</Text>
    <Text accessibilityRole="header" style={heading}>{h.notifications}</Text>
    <Text>{push?.offered === false ? strings.settings.notifications.notYetHint : h.notificationsBody}</Text>
    <ThemedButton title={h.notificationSettings} variant="secondary" onPress={() => router.push('/notifications')} />
    <ThemedButton title={h.about} variant="secondary" onPress={() => router.push('/about')} />
  </ScrollView>;
}
