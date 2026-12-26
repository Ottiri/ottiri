import { useFocusEffect, useRouter } from 'expo-router';
import { useCallback, useState } from 'react';
import { View } from 'react-native';
import { ProjectsList } from '../ui/ProjectsList';
import { ThemedButton, ThemedText } from '../ui/ThemedControls';
import { useRing } from '../ring/context';
import { useAppearance } from '../theme/AppearanceProvider';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';

export default function Projects() {
  const [focused, setFocused] = useState(false);
  const router = useRouter();
  const { snapshot } = useRing();
  const { palette } = useAppearance();
  const { isLocked } = useAppLock();
  const copy = strings.projects;
  useFocusEffect(useCallback(() => { setFocused(true); return () => setFocused(false); }, []));
  return (
    <View style={{ flex: 1, backgroundColor: palette.bg }}>
      <View style={{ padding: 16, gap: 8 }}>
        <ThemedButton title={copy.newChat} onPress={() => { if (!isLocked()) router.push('/new'); }} />
        {snapshot.hosts.length === 0 ? (
          <ThemedText>{snapshot.link.kind === 'connected' && snapshot.rosterVersion > 0 ? copy.noHosts : copy.waitingForRelay}</ThemedText>
        ) : null}
      </View>
      <ProjectsList focused={focused} />
    </View>
  );
}
