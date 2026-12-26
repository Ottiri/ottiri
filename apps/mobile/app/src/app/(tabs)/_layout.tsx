import { Tabs } from 'expo-router';
import { strings } from '../../strings';
import { useAppearance } from '../../theme/AppearanceProvider';
import { Dock } from '../../ui/Dock';

/** The Inbox comes first; the dock keeps the prototype's order. */
export const unstable_settings = { initialRouteName: 'inbox' };

export default function MainTabs() {
  const { palette } = useAppearance();
  return (
    <Tabs initialRouteName="inbox" backBehavior="initialRoute" tabBar={(props) => <Dock {...props} />}
      screenOptions={{ headerShown: false, sceneStyle: { backgroundColor: palette.bg } }}>
      <Tabs.Screen name="board" options={{ title: strings.overview.board }} />
      <Tabs.Screen name="inbox" options={{ title: strings.inbox.title }} />
      <Tabs.Screen name="terminals" options={{ title: strings.overview.terminals }} />
    </Tabs>
  );
}
