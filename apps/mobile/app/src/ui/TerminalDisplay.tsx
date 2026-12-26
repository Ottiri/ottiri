import { useFocusEffect, useNavigation } from 'expo-router';
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from 'react';
import { AccessibilityInfo, AppState, BackHandler, Pressable, ScrollView, StyleSheet, Text as NativeText, View } from 'react-native';
import { useAppLock } from '../security/AppLockProvider';
import type { DisplayOptions, HistoryAction, TerminalHistory } from '../terminal/bridge';
import type { Size } from '../terminal/useLiveTerminal';
import { useAppearance } from '../theme/AppearanceProvider';
import { minimumTarget, ThemedSwitch, ThemedText as Text } from './ThemedControls';
import { loadTerminalDisplayPreference, saveTerminalDisplayPreference, terminalFontSizes } from './terminalDisplayPreference';

const copy = {
  title: 'Terminal display',
  close: 'Close display controls',
  textSize: 'Text size',
  sizeLabel: (size: number) => `Text size ${size}`,
  fit: 'Fit width',
  fitHint: 'Shrink text as needed to fit the columns on this phone.',
  local: 'Display settings change only this phone’s view. Sending input may resize the Terminal to fit this phone.',
  grid: ({ cols, rows }: Size) => `Terminal grid: ${cols} columns × ${rows} rows`,
  noGrid: 'Terminal grid: not yet available',
  alternate: 'This screen has no scrollback. You can still pan to see more of the current screen.',
  older: 'Older',
  newer: 'Newer',
  live: 'Live',
  olderLabel: 'Older output',
  newerLabel: 'Newer output',
  liveLabel: 'Return to live output',
  saveFailed: 'Couldn’t save your display settings. These changes apply only to this view.',
};

interface TerminalDisplayProps {
  size: Size | null;
  history: TerminalHistory;
  onDisplay(value: DisplayOptions): void;
  onHistory(action: HistoryAction): void;
}

type PanelMode = 'closed' | 'settings' | 'history';
const DisplaySlot = createContext<((panel: ReactNode) => void) | null>(null);
const DisplayContent = createContext<ReactNode>(null);

export function TerminalDisplayProvider({ children }: { children: ReactNode }) {
  const [panel, setPanel] = useState<ReactNode>(null);
  return (
    <DisplaySlot.Provider value={setPanel}>
      <DisplayContent.Provider value={panel}>{children}</DisplayContent.Provider>
    </DisplaySlot.Provider>
  );
}

/** Mount alongside the WebView: over its bounds, without laying it out or taking keyboard focus. */
export function TerminalDisplayPanel() {
  const panel = useContext(DisplayContent);
  return panel === null ? null : <View testID="terminal-display-overlay" pointerEvents="box-none" style={styles.overlay}>{panel}</View>;
}

export function TerminalDisplay({ size, history, onDisplay, onHistory }: TerminalDisplayProps) {
  const { palette } = useAppearance();
  const { locked, isLocked } = useAppLock();
  const navigation = useNavigation();
  const setPanel = useContext(DisplaySlot);
  if (!setPanel) throw new Error('TerminalDisplay requires TerminalDisplayProvider');
  const [mode, setMode] = useState<PanelMode>('closed');
  const [preference, setPreference] = useState(loadTerminalDisplayPreference);
  const current = useRef(preference);
  const [saveFailed, setSaveFailed] = useState(false);
  const trigger = useRef<View>(null);
  const expanded = !locked && mode !== 'closed';
  const canInteract = useCallback(
    () => !isLocked() && navigation.isFocused() && AppState.currentState === 'active',
    [isLocked, navigation],
  );
  const close = useCallback(() => {
    setMode('closed');
    if (canInteract() && trigger.current) AccessibilityInfo.sendAccessibilityEvent(trigger.current, 'focus');
  }, [canInteract]);

  // A new callback from the screen is not itself a display change.
  const display = useRef(onDisplay);
  useLayoutEffect(() => { display.current = onDisplay; }, [onDisplay]);
  useEffect(() => { display.current(current.current); }, []);
  const change = (patch: Partial<DisplayOptions>) => {
    if (!canInteract()) return;
    const next = { ...current.current, ...patch };
    const changed = next.fontSize !== current.current.fontSize || next.fitWidth !== current.current.fitWidth;
    if (!changed && !saveFailed) return;
    if (changed) {
      current.current = next;
      setPreference(next);
      onDisplay(next);
    }
    setSaveFailed(!saveTerminalDisplayPreference(next));
  };
  const browse = (action: HistoryAction) => {
    if (!canInteract() || history.alternate || !(action === 'older' ? history.older : history.newer)) return;
    // Leave the buttons in place but uncover the output after the first page turn.
    if (action === 'live') close(); // Reveal the prompt under the toolbar.
    else setMode('history');
    onHistory(action);
  };

  useFocusEffect(useCallback(() => () => setMode('closed'), []));
  useEffect(() => { if (locked) setMode('closed'); }, [locked]);
  useEffect(() => {
    if (!expanded) return;
    const sub = AppState.addEventListener('change', state => { if (state !== 'active') setMode('closed'); });
    return () => sub.remove();
  }, [expanded]);
  useEffect(() => {
    if (!expanded) return;
    const sub = BackHandler.addEventListener('hardwareBackPress', () => {
      if (!canInteract()) return false;
      close();
      return true;
    });
    return () => sub.remove();
  }, [expanded, canInteract, close]);

  // The key bar's bounds clip hit tests, so render the panel in the WebView's parent.
  // Publishing content only updates the outlet, not the key bar or the Terminal.
  useLayoutEffect(() => {
    setPanel(expanded ? (
      <DisplayControls
        browsing={mode === 'history'} size={size} history={history}
        preference={preference} saveFailed={saveFailed}
        change={change} browse={browse} close={close}
      />
    ) : null);
  });
  useLayoutEffect(() => () => setPanel(null), [setPanel]);

  const target = minimumTarget();
  return (
    <Pressable
      ref={trigger}
      testID="terminal-display"
      accessibilityRole="button"
      accessibilityLabel={copy.title}
      accessibilityState={{ expanded, disabled: locked }}
      disabled={locked}
      onPress={() => {
        if (!canInteract()) return;
        if (expanded) close();
        else setMode('settings');
      }}
      style={({ pressed }) => [styles.trigger, {
        minWidth: target, minHeight: target,
        backgroundColor: expanded || pressed ? palette.accentTint : palette.surface2,
      }]}
    >
      <Text maxFontSizeMultiplier={1.35} style={[styles.triggerText, expanded && { color: palette.accentText }]}>Aa</Text>
    </Pressable>
  );
}

function DisplayControls({ browsing, size, history, preference, saveFailed, change, browse, close }: {
  browsing: boolean;
  size: Size | null;
  history: TerminalHistory;
  preference: DisplayOptions;
  saveFailed: boolean;
  change(patch: Partial<DisplayOptions>): void;
  browse(action: HistoryAction): void;
  close(): void;
}) {
  const { palette } = useAppearance();
  const title = useRef<NativeText>(null);
  const focused = useRef(false);
  return (
    <View
      testID="terminal-display-panel"
      style={[styles.panel, { backgroundColor: palette.surface, borderColor: palette.border, shadowColor: palette.shadow }]}
    >
      {!browsing || history.alternate ? (
        <ScrollView
          style={styles.scroll}
          contentContainerStyle={styles.settings}
          keyboardShouldPersistTaps="always"
        >
          {!browsing ? (
            <>
              <NativeText
                accessible accessibilityRole="header" ref={title} style={[styles.heading, { color: palette.text }]}
                onLayout={() => {
                  if (!focused.current && title.current) {
                    focused.current = true;
                    AccessibilityInfo.sendAccessibilityEvent(title.current, 'focus');
                  }
                }}
              >{copy.title}</NativeText>
              <Text style={styles.label}>{copy.textSize}</Text>
              <View accessibilityRole="radiogroup" style={styles.row}>
                {terminalFontSizes.map(fontSize => (
                  <DisplayButton
                    key={fontSize} id={`size-${fontSize}`} label={copy.sizeLabel(fontSize)}
                    checked={fontSize === preference.fontSize} onPress={() => change({ fontSize })}
                  >{String(fontSize)}</DisplayButton>
                ))}
              </View>
              <View style={styles.fit}>
                <View style={styles.fitCopy}>
                  <Text style={styles.label} accessible={false} importantForAccessibility="no">{copy.fit}</Text>
                  <Text style={{ color: palette.text2 }}>{copy.fitHint}</Text>
                </View>
                <ThemedSwitch testID="terminal-fit-width" accessibilityLabel={copy.fit}
                  value={preference.fitWidth} onValueChange={fitWidth => change({ fitWidth })} />
              </View>
              <Text style={{ color: palette.text2 }}>{size ? copy.grid(size) : copy.noGrid}</Text>
              <Text style={{ color: palette.text2 }}>{copy.local}</Text>
              {saveFailed ? <Text accessibilityRole="alert" style={{ color: palette.danger }}>{copy.saveFailed}</Text> : null}
            </>
          ) : null}
          {history.alternate ? <Text style={{ color: palette.text2 }}>{copy.alternate}</Text> : null}
        </ScrollView>
      ) : null}
      <View style={[styles.row, styles.toolbar]}>
        {!history.alternate ? (
          <>
            <DisplayButton id="older" label={copy.olderLabel} disabled={!history.older} onPress={() => browse('older')}>{copy.older}</DisplayButton>
            <DisplayButton id="newer" label={copy.newerLabel} disabled={!history.newer} onPress={() => browse('newer')}>{copy.newer}</DisplayButton>
            <DisplayButton id="live" label={copy.liveLabel} disabled={!history.newer} onPress={() => browse('live')}>{copy.live}</DisplayButton>
          </>
        ) : null}
        <DisplayButton id="close" label={copy.close} compact onPress={close}>×</DisplayButton>
      </View>
    </View>
  );
}

function DisplayButton({ id, label, checked, compact, disabled = false, onPress, children }: {
  id: string;
  label: string;
  checked?: boolean;
  compact?: boolean;
  disabled?: boolean;
  onPress(): void;
  children: string;
}) {
  const { palette } = useAppearance();
  const target = minimumTarget();
  return (
    <Pressable
      testID={`terminal-display-${id}`}
      accessibilityRole={checked === undefined ? 'button' : 'radio'}
      accessibilityLabel={label}
      accessibilityState={{ checked, disabled }} disabled={disabled}
      onPress={onPress}
      style={({ pressed }) => [
        styles.button, !compact && styles.grow,
        {
          minHeight: target, minWidth: target,
          backgroundColor: !disabled && (checked || pressed) ? palette.accentTint : palette.surface2,
          borderColor: checked ? palette.accent : 'transparent',
        },
      ]}
    >
      <Text style={[styles.buttonText, {
        fontSize: compact ? 22 : 14,
        color: disabled ? palette.text2 : checked ? palette.accentText : palette.text,
      }]}>{children}</Text>
    </Pressable>
  );
}

const styles = StyleSheet.create({
  trigger: { marginLeft: 4, alignItems: 'center', justifyContent: 'center', borderRadius: 6 },
  triggerText: { fontSize: 15, fontWeight: '600' },
  overlay: { ...StyleSheet.absoluteFill, alignItems: 'flex-start', justifyContent: 'flex-end', padding: 6, zIndex: 1 },
  panel: {
    width: '100%', maxWidth: 380, maxHeight: '100%', flexShrink: 1,
    borderWidth: 1, borderRadius: 12, overflow: 'hidden', elevation: 4,
  },
  scroll: { flexGrow: 0, flexShrink: 1 },
  settings: { padding: 10, gap: 6 },
  heading: { fontSize: 17, fontWeight: '600' },
  label: { fontWeight: '600' },
  fit: { flexDirection: 'row', alignItems: 'center', gap: 6 },
  fitCopy: { flex: 1 },
  row: { flexDirection: 'row', gap: 4 },
  toolbar: { padding: 6, justifyContent: 'flex-end' },
  button: { borderWidth: 1, borderRadius: 6, justifyContent: 'center', alignItems: 'center', paddingHorizontal: 2 },
  grow: { flex: 1 },
  buttonText: { textAlign: 'center', fontWeight: '600' },
});
