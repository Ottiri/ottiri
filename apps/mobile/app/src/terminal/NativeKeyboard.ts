import { requireNativeViewManager } from 'expo-modules-core';
import type { Ref } from 'react';
import type { ViewProps } from 'react-native';

export interface KeyboardHandle {
  focus(): Promise<void>;
  blur(): Promise<void>;
}
export interface NativeKey {
  generation: string;
  kind: string;
  text?: string;
}
interface KeyboardProps extends ViewProps {
  ref: Ref<KeyboardHandle>;
  active: boolean;
  generation: string;
  onTerminalInput(e: { nativeEvent: NativeKey }): void;
  onTerminalFocus(e: { nativeEvent: { generation: string; focused: boolean } }): void;
}
export const NativeKeyboard = requireNativeViewManager<KeyboardProps>('OttiriTerminalInput');
