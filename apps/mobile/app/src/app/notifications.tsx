import { ScrollView } from 'react-native';
import { NotificationsSection } from '../screens/Settings';
import { useAppearance } from '../theme/AppearanceProvider';
import { useBottomInset } from '../ui/useBottomInset';
export default function Notifications() {
  const { palette } = useAppearance();
  const bottom = useBottomInset();
  return <ScrollView style={{ backgroundColor: palette.bg }} contentContainerStyle={[{ padding: 16 }, bottom]}><NotificationsSection /></ScrollView>;
}
