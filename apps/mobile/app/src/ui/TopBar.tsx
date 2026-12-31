// The bar over the Inbox, the Board and the Terminals: which Project is shown, search, the
// computers, the settings and a new chat.
import { useRouter, type Href } from 'expo-router';
import { useState } from 'react';
import { Modal, Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { Icon, Otter, type IconName } from './Icon';
import { projectCounts } from './overview';
import { useOverview } from './OverviewProvider';
import { HEADER_MAX_FONT_SCALE, minimumTarget, ThemedText as Text, ThemedTextInput } from './ThemedControls';

const o = strings.overview;

export function TopBar() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { top } = useSafeAreaInsets();
  const router = useRouter();
  const { isLocked } = useAppLock();
  const { snapshot } = useRing();
  const { project, query, setQuery, searching, setSearching } = useOverview();
  const [picking, setPicking] = useState(false);
  const projectName = project === null ? o.allProjects
    : snapshot.projects?.find((p) => p.id === project)?.name ?? strings.project.none;
  const go = (route: Href) => { if (!isLocked()) router.push(route); };
  const button = (testID: string, label: string, name: IconName, onPress: () => void, on = false) => (
    <Pressable testID={testID} accessibilityRole="button" accessibilityLabel={label} accessibilityState={{ selected: on }}
      onPress={onPress} style={({ pressed }) => [styles.icon, pressed && styles.pressed]}>
      <Icon name={name} size={18} color={on ? palette.accentText : palette.text2} />
    </Pressable>
  );
  return (
    <View style={[styles.bar, { paddingTop: top }]}>
      <View style={styles.row}>
        <Otter size={32} />
        <Pressable testID="project-picker" accessibilityRole="button" accessibilityLabel={`${o.pickProject}. ${projectName}`}
          onPress={() => { if (!isLocked()) setPicking(true); }} style={({ pressed }) => [styles.picker, pressed && styles.pressed]}>
          <Text style={styles.project} numberOfLines={1} maxFontSizeMultiplier={HEADER_MAX_FONT_SCALE}>{projectName}</Text>
          <Icon name="chevron" size={14} color={palette.text2} />
        </Pressable>
        {button('search-toggle', searching ? o.closeSearch : o.search, 'search', () => {
          if (searching) setQuery('');
          setSearching(!searching);
        }, searching)}
        {button('open-devices', o.computers, 'hosts', () => go('/devices'))}
        {button('open-settings', o.settings, 'settings', () => go('/settings'))}
        <Pressable testID="new-chat" accessibilityRole="button" accessibilityLabel={strings.newChat.openA11y}
          onPress={() => go('/new')} style={({ pressed }) => [styles.add, pressed && styles.pressed]}>
          <Icon name="plus" size={17} color={palette.onAccent} />
        </Pressable>
      </View>
      {searching ? (
        <View style={styles.search}>
          <ThemedTextInput testID="inbox-search" accessibilityLabel={strings.inbox.search} placeholder={strings.inbox.search}
            value={query} onChangeText={setQuery} autoFocus autoCorrect={false} autoCapitalize="none" returnKeyType="search"
            style={styles.input} />
          {query.length > 0 ? (
            <Pressable testID="inbox-clear-search" accessibilityRole="button" accessibilityLabel={strings.inbox.clearSearch}
              onPress={() => setQuery('')} style={({ pressed }) => [styles.icon, pressed && styles.pressed]}>
              <Icon name="cross" size={16} color={palette.text2} />
            </Pressable>
          ) : null}
        </View>
      ) : null}
      {picking ? <ProjectSheet onClose={() => setPicking(false)} onMore={() => { setPicking(false); go('/projects'); }} /> : null}
    </View>
  );
}

function ProjectSheet({ onClose, onMore }: { onClose: () => void; onMore: () => void }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { bottom } = useSafeAreaInsets();
  const { snapshot } = useRing();
  const { project, setProject } = useOverview();
  const { locked } = useAppLock();
  const row = (id: string, name: string, value: string | null, detail: string | null) => (
    <Pressable key={id} testID={id} accessibilityRole="button" accessibilityState={{ selected: project === value }}
      onPress={() => { setProject(value); onClose(); }}
      style={({ pressed }) => [styles.pick, project === value && styles.picked, pressed && styles.pressed]}>
      <Icon name="folder" size={18} color={palette.accentText} />
      <Text style={styles.pickName} numberOfLines={2}>{name}</Text>
      {detail ? <Text style={styles.small}>{detail}</Text> : null}
    </Pressable>
  );
  // A lock closes the sheet: it lies over the lock screen otherwise.
  return (
    <Modal visible={!locked} transparent animationType="fade" onRequestClose={onClose} statusBarTranslucent navigationBarTranslucent>
      <Pressable testID="project-sheet-close" accessibilityRole="button" accessibilityLabel={o.closeProjects} style={styles.scrim} onPress={onClose} />
      <View style={[styles.sheet, { paddingBottom: 14 + bottom }]} accessibilityViewIsModal>
        <Text accessibilityRole="header" style={styles.sheetTitle}>{o.pickProject}</Text>
        <ScrollView contentContainerStyle={styles.sheetList}>
          {row('project-all', o.allProjects, null, null)}
          {projectCounts(snapshot).map(({ id, name, count }) => row(`project-${id || 'none'}`, name, id, o.projectCount(count)))}
          <Pressable testID="projects-more" accessibilityRole="button" onPress={onMore}
            style={({ pressed }) => [styles.more, pressed && styles.pressed]}>
            <Text style={styles.moreText}>{o.projectsMore}</Text>
            <Icon name="closed" size={16} color={palette.accentText} />
          </Pressable>
        </ScrollView>
      </View>
    </Modal>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  bar: { backgroundColor: palette.bar, borderBottomWidth: 1, borderBottomColor: palette.border },
  row: { minHeight: 56, flexDirection: 'row', alignItems: 'center', paddingHorizontal: 11, paddingVertical: 4 },
  picker: { flex: 1, minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 6, paddingHorizontal: 10 },
  project: { fontSize: 14, fontWeight: '500', flexShrink: 1 },
  icon: { width: 42, minHeight: minimumTarget(), alignItems: 'center', justifyContent: 'center', borderRadius: 10 },
  add: { width: 42, height: 42, marginStart: 4, borderRadius: 9, alignItems: 'center', justifyContent: 'center', backgroundColor: palette.accent },
  pressed: { opacity: 0.65 },
  search: { flexDirection: 'row', alignItems: 'center', marginHorizontal: 11, marginBottom: 8, borderRadius: 10, borderWidth: 1,
    borderColor: palette.border, backgroundColor: palette.surface },
  input: { flex: 1, fontSize: 15, backgroundColor: 'transparent' },
  scrim: { ...StyleSheet.absoluteFill, backgroundColor: palette.scrim },
  sheet: { position: 'absolute', left: 0, right: 0, bottom: 0, maxHeight: '75%', backgroundColor: palette.surface,
    borderTopLeftRadius: 18, borderTopRightRadius: 18, borderWidth: 1, borderBottomWidth: 0, borderColor: palette.border,
    paddingTop: 18, paddingHorizontal: 14, gap: 12 },
  sheetTitle: { fontSize: 17, fontWeight: '700', paddingHorizontal: 4 },
  sheetList: { gap: 8 },
  pick: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 12, padding: 12, borderRadius: 11,
    borderWidth: 1, borderColor: palette.border, backgroundColor: palette.surface2 },
  picked: { backgroundColor: palette.accentTint, borderColor: palette.accentText },
  pickName: { flex: 1, fontSize: 14, fontWeight: '600' },
  small: { fontSize: 12, color: palette.text2 },
  more: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', paddingHorizontal: 12 },
  moreText: { fontSize: 14, fontWeight: '600', color: palette.accentText },
});
