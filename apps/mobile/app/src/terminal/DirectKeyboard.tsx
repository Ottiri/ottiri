import { useIsFocused } from 'expo-router';
import { useCallback, useEffect, useImperativeHandle, useLayoutEffect, useRef, useState, type Ref } from 'react';
import { AppState, Pressable, StyleSheet, View } from 'react-native';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import { minimumTarget, ThemedText as Text } from '../ui/ThemedControls';
import { NativeKeyboard, type KeyboardHandle, type NativeKey } from './NativeKeyboard';
import type { LiveView } from './useLiveTerminal';

export interface DirectHandle { focus(): void; blur(): void }

// Only the native keyboard can produce these events. Text is never decoded as
// terminal actions: a pasted newline must not turn a paste into a command.
function dispatch(key: NativeKey, live: LiveView): boolean | 'blocked' {
  switch (key.kind) {
    case 'text':
    case 'paste':
      if (typeof key.text !== 'string' || !key.text || /[\p{Cc}\p{Cs}\u2028\u2029]/u.test(key.text)) return 'blocked';
      return live.direct(key.text);
    case 'backspace': return live.direct('\x7f');
    case 'escape': return live.pressKey('esc');
    case 'enter': case 'tab': case 'up': case 'down': case 'left': case 'right':
      return live.pressKey(key.kind);
    default: return 'blocked';
  }
}

let nextGeneration = 0;

export function DirectKeyboard({ live, enabled, handle, completion, onFocusChange }: {
  live: LiveView; enabled: boolean; handle: Ref<DirectHandle>; completion?: string;
  onFocusChange(value: boolean): void;
}) {
  const { palette } = useAppearance();
  const { isLocked } = useAppLock();
  const inRoute = useIsFocused();
  const [foreground, setForeground] = useState(AppState.currentState === 'active');
  const active = enabled && foreground && inRoute && live.pageReady;
  const sink = useRef<KeyboardHandle>(null);
  const [focused, setFocused] = useState(false);
  const [notice, setNotice] = useState<string>();
  const [sequence, setGeneration] = useState(() => String(++nextGeneration));
  // Native events can arrive at the latest listener, not the listener that
  // captured the key. Never treat an old key as handling a new completion.
  const generation = `${sequence}:${completion ?? ''}`;
  const current = useRef<string | null>(null);
  const hasFocus = useRef(false);
  const typing = live.typing;
  const resign = useCallback(() => {
    current.current = null;
    if (hasFocus.current) typing(false);
    hasFocus.current = false;
    setFocused(false);
    onFocusChange(false);
    void sink.current?.blur().catch(() => {});
    setGeneration(String(++nextGeneration));
  }, [typing, onFocusChange]);
  useLayoutEffect(() => { if (!active) resign(); }, [active, resign]);
  useLayoutEffect(() => {
    if (!active) return;
    current.current = generation;
    return () => { current.current = null; };
  }, [active, generation]);
  // Changing the completion fence does not by itself end responder focus.
  useLayoutEffect(() => () => {
    if (hasFocus.current) { typing(false); onFocusChange(false); }
    hasFocus.current = false;
  }, [typing, onFocusChange]);
  useEffect(() => {
    const sub = AppState.addEventListener('change', state => {
      if (state !== 'active') resign();
      setForeground(state === 'active');
    });
    return () => sub.remove();
  }, [resign]);
  const allowed = (id: string) => active && id === generation && current.current === id && !isLocked() && AppState.currentState === 'active';
  const focus = () => {
    if (!allowed(generation)) return;
    setNotice(undefined);
    void sink.current?.focus().catch(() => setNotice(strings.terminalView.keyDropped));
  };
  useImperativeHandle(handle, () => ({ focus, blur: resign }));
  const label = focused ? strings.terminalView.typingDirect : strings.terminalView.typeDirect;
  return (
    <View style={{ flex: 1 }}>
      <NativeKeyboard ref={sink} testID="terminal-native-input" style={StyleSheet.absoluteFill}
        pointerEvents="none" accessible={false} active={active} generation={generation}
        onTerminalFocus={({ nativeEvent: e }) => {
          if (!allowed(e.generation)) return;
          if (!e.focused) { if (hasFocus.current) resign(); return; }
          hasFocus.current = true;
          setFocused(true);
          onFocusChange(true);
          typing(true);
        }}
        onTerminalInput={({ nativeEvent: e }) => {
          if (!allowed(e.generation) || !hasFocus.current) return;
          const sent = dispatch(e, live);
          if (sent !== true) {
            resign();
            setNotice(sent === 'blocked' ? strings.terminalView.pasteBlocked : strings.terminalView.keyDropped);
          } else {
            typing(true);
          }
        }}
      />
      <Pressable testID="terminal-direct-focus" accessibilityRole="button" accessibilityLabel={label}
        accessibilityHint={strings.terminalView.directHint} accessibilityState={{ disabled: !active, selected: focused }}
        disabled={!active} onPress={focus} style={{ minHeight: minimumTarget(), justifyContent: 'center',
          borderRadius: 6, paddingHorizontal: 10, backgroundColor: focused ? palette.accentTint : palette.surface2 }}>
        <Text style={{ color: notice ? palette.danger : focused ? palette.accentText : palette.text }} accessibilityLiveRegion="polite">
          {notice ?? label}
        </Text>
      </Pressable>
    </View>
  );
}
