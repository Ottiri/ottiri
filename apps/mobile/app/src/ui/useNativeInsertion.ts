import { useRef, type RefObject } from 'react';
import { findNodeHandle, type TextInput } from 'react-native';
import type { NativeSyntheticEvent, TextInputChangeEventData } from 'react-native';

/** The inserted/replacement span, not a length or keypress heuristic (IME and paste too). */
export function hasPrintableInsertion(before: string, after: string): boolean {
  if (before === after) return false;
  const old = Array.from(before), next = Array.from(after);
  let start = 0;
  while (start < old.length && start < next.length && old[start] === next[start]) start++;
  let b = old.length, a = next.length;
  while (b > start && a > start && old[b - 1] === next[a - 1]) { b--; a--; }
  return /[^\p{Cc}\p{Cf}\p{Cs}]/u.test(next.slice(start, a).join(''));
}

/** Logical controlled-value generations fence old callbacks without replacing the native
 * input. Counts stay monotonic for that mounted target, including across Send/restore/Edit. */
export function useNativeInsertion(
  value: string,
  input: RefObject<TextInput | null>,
  changed: (text: string) => void,
  inserted: () => void,
) {
  const state = useRef({ controlled: value, value, count: -1, target: null as number | null, generation: 0 });
  const s = state.current;
  if (s.controlled !== value) {
    if (s.value !== value) { s.value = value; s.generation++; }
    s.controlled = value;
  }
  const generation = s.generation;
  // RN invokes these two callbacks synchronously, in order, for one native change event.
  let change: { text: string; target: number; accepted: boolean } | undefined;
  const onChange = (e: NativeSyntheticEvent<TextInputChangeEventData>) => {
    const { text, eventCount, target } = e.nativeEvent;
    change = { text, target, accepted: false };
    const mountedTarget = input.current && findNodeHandle(input.current);
    if (mountedTarget == null || target !== mountedTarget || !Number.isInteger(eventCount) || eventCount < 0) return;
    if (s.target !== mountedTarget) { s.target = mountedTarget; s.count = -1; }
    if (eventCount <= s.count) return;
    // Even a rejected old-generation callback consumes its native event count, so an echo
    // of that event through the current callback cannot turn restoration into insertion.
    s.count = eventCount;
    if (s.generation !== generation) return;
    change.accepted = true;
    const insertion = hasPrintableInsertion(s.value, text);
    s.value = text;
    if (insertion) inserted();
  };
  const onChangeText = (text: string) => {
    const event = change;
    change = undefined;
    if (!input.current || s.generation !== generation) return;
    if (event && (!event.accepted || event.text !== text || findNodeHandle(input.current) !== event.target)) return;
    changed(text);
  };
  return { onChange, onChangeText };
}
