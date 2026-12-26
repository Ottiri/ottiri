import React, { useImperativeHandle } from 'react';
import { View, type ViewProps } from 'react-native';
import type { KeyboardHandle } from '../../src/terminal/NativeKeyboard';

export const keyboard = { focus: jest.fn(async () => {}), blur: jest.fn(async () => {}) };
export const NativeKeyboard = React.forwardRef<KeyboardHandle, ViewProps>((props, ref) => {
  useImperativeHandle(ref, () => keyboard);
  return <View {...props} />;
});
