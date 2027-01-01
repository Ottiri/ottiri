// What a person can do with a Project: the menu of its heading.
import { useRouter } from 'expo-router';
import { useState } from 'react';
import { Pressable, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import type { Project, ProjectChange } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { BottomSheet } from './BottomSheet';
import { projectError, ProjectNameForm, ProjectPicker } from './ProjectPicker';
import { newProjectChatRoute } from './routes';
import { minimumTarget, ThemedSwitch, ThemedText as Text } from './ThemedControls';

const p = strings.project;

export function ProjectMenu({ project, onClose }: { project: Project; onClose: () => void }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { client, snapshot } = useRing();
  const { isLocked } = useAppLock();
  const router = useRouter();
  const [view, setView] = useState<'actions' | 'rename' | 'join' | 'separate' | 'delete'>('actions');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const change = async (what: ProjectChange, stay = false) => {
    if (busy || isLocked()) return;
    setBusy(true);
    setError(null);
    try {
      await client.changeProject(what);
      if (stay) setBusy(false);
      else onClose();
    } catch (e) {
      setError(projectError(e, ''));
      setBusy(false);
    }
  };
  const back = () => { setView('actions'); setError(null); };
  const action = (testID: string, title: string, onPress: () => void, danger = false) => (
    <Pressable testID={testID} accessibilityRole="button" accessibilityState={{ disabled: busy }} disabled={busy} onPress={onPress}
      style={({ pressed }) => [styles.action, pressed && styles.pressed]}>
      <Text style={[styles.actionText, danger && styles.danger]}>{title}</Text>
    </Pressable>
  );
  const toggle = (testID: string, title: string, value: boolean, off: boolean, what: (on: boolean) => ProjectChange) => (
    <View style={styles.switchRow}>
      <Text style={styles.switchText}>{title}</Text>
      <ThemedSwitch testID={testID} accessibilityLabel={title} value={value} disabled={busy || off}
        onValueChange={(on) => void change(what(on), true)} />
    </View>
  );
  const { id, name } = project;
  return (
    <BottomSheet testID="project-menu" onClose={onClose}>
      {view === 'rename' ? (
        <ProjectNameForm title={p.renameTitle} hint={p.renameHint} initial={name} save={p.save} busy={busy} error={error}
          onSave={(to) => void change({ kind: 'rename', project: id, name: to })} onCancel={back} />
      ) : view === 'join' ? (
        <ProjectPicker title={p.joinTitle(name)} hint={p.joinHint} busy={busy} error={error} empty={p.joinNone}
          options={(snapshot.projects ?? []).filter((x) => x.changeable && x.id !== id)}
          onPick={(into) => void change({ kind: 'join', project: id, into })} onCancel={back} />
      ) : view === 'separate' ? (
        <ProjectPicker title={p.separateTitle(name)} hint={p.separateHint} busy={busy} error={error}
          options={project.parts.map((x) => ({ id: x.id, name: x.name, detail: x.place }))}
          onPick={(part) => void change({ kind: 'separate', part })} onCancel={back} />
      ) : view === 'delete' ? (
        <View testID="project-delete-confirm" style={styles.confirm}>
          <Text accessibilityRole="header" style={styles.title}>{p.deleteTitle(name)}</Text>
          <Text style={styles.hint}>{p.deleteHint}</Text>
          {error ? <Text testID="project-error" style={styles.danger}>{error}</Text> : null}
          {action('project-delete-ok', p.deleteConfirm, () => void change({ kind: 'delete', project: id }), true)}
          {action('project-delete-cancel', p.cancel, back)}
        </View>
      ) : (
        <>
          <Text accessibilityRole="header" style={styles.title}>{name}</Text>
          {action('project-new-session', p.newSession, () => {
            if (isLocked()) return;
            onClose();
            router.push(newProjectChatRoute(id) as never);
          })}
          {project.changeable ? (
            <>
              {action('project-rename', p.rename, () => setView('rename'))}
              {action('project-join', p.join, () => setView('join'))}
              {project.parts.length > 0 ? action('project-separate', p.separate, () => setView('separate')) : null}
              {toggle('project-communicate', p.communicate, project.communicates === true, false, (on) => ({ kind: 'communicate', project: id, on }))}
              {project.managerAnswers === undefined ? null : (
                <>
                  {toggle('project-manager-answers', p.managerAnswers, project.managerAnswers, !project.communicates, (on) => ({ kind: 'answers', project: id, on }))}
                  <Text style={styles.hint}>{p.managerAnswersHint}</Text>
                </>
              )}
              {error ? <Text testID="project-error" style={styles.danger}>{error}</Text> : null}
              {action('project-delete', p.delete, () => setView('delete'), true)}
            </>
          ) : <Text testID="project-old-host" style={styles.hint}>{p.updateHost}</Text>}
          {action('project-menu-cancel', p.cancel, onClose)}
        </>
      )}
    </BottomSheet>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  title: { fontSize: 18, fontWeight: '600', color: palette.text },
  hint: { color: palette.text2, fontSize: 13, lineHeight: 18 },
  action: { minHeight: minimumTarget(), justifyContent: 'center', paddingVertical: 10 },
  switchRow: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 12 },
  switchText: { color: palette.text, fontSize: 16, flexShrink: 1 },
  actionText: { color: palette.accentText, fontSize: 16 },
  danger: { color: palette.danger },
  confirm: { gap: 8 },
  pressed: { opacity: 0.65 },
});
