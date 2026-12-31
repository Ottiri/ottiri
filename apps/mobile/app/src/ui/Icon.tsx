// The line icons and the otter, with the same outlines as the native desktop (parts.slint).
// The line icons are Lucide's (ISC; see the licences).
import { View } from 'react-native';
import Svg, { Circle, Ellipse, G, Path, Rect } from 'react-native-svg';

export const ICONS = {
  terminal: 'M7 11l2-2-2-2M11 13h4M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2z',
  laptop: 'M18 5a2 2 0 0 1 2 2v8.526a2 2 0 0 0 .212.897l1.068 2.127a1 1 0 0 1-.9 1.45H3.62a1 1 0 0 1-.9-1.45l1.068-2.127A2 2 0 0 0 4 15.526V7a2 2 0 0 1 2-2zM20.054 15.987H3.946',
  chevron: 'M6 9l6 6 6-6',
  closed: 'M9 6l6 6-6 6',
  agent: 'M12 8V4H8M6 8h12a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2zM2 14h2M20 14h2M15 13v2M9 13v2',
  board: 'M5 3h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2zM9 3v18M15 3v18',
  inbox: 'M22 12H16L14 15H10L8 12H2M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11',
  attention: 'M12 2a10 10 0 1 0 0 20a10 10 0 1 0 0-20zM12 8v4M12 16h.01',
  progress: 'M10.1 2.182a10 10 0 0 1 3.8 0M13.9 21.818a10 10 0 0 1-3.8 0M17.609 3.721a10 10 0 0 1 2.69 2.7M2.182 13.9a10 10 0 0 1 0-3.8M20.279 17.609a10 10 0 0 1-2.7 2.69M21.818 10.1a10 10 0 0 1 0 3.8M3.721 6.391a10 10 0 0 1 2.7-2.69M6.391 20.279a10 10 0 0 1-2.69-2.7',
  done: 'M12 2a10 10 0 1 0 0 20a10 10 0 1 0 0-20zM16 9l-5.5 5.5L8 12',
  question: 'M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1zM9 9.5a3 2.5 0 0 1 6 0c0 2-2 2-3 3.5M12 17h.01',
  arrow: 'M5 12h14M12 5l7 7-7 7',
  offline: 'M12 20h.01M8.5 16.429a5 5 0 0 1 7 0M5 12.859a10 10 0 0 1 5.17-2.69M19 12.859a10 10 0 0 0-2.007-1.523M2 8.82a15 15 0 0 1 4.177-2.643M22 8.82a15 15 0 0 0-11.288-3.764M2 2l20 20',
  search: 'M11 3a8 8 0 1 0 0 16a8 8 0 1 0 0-16zM21 21l-4.3-4.3',
  settings: 'M20 7h-9M14 17H5M17 14a3 3 0 1 0 0 6a3 3 0 1 0 0-6zM7 4a3 3 0 1 0 0 6a3 3 0 1 0 0-6z',
  plus: 'M5 12h14M12 5v14',
  hosts: 'M10 14v4M18 5a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v7a2 2 0 0 0 2 2h7M7 18h4M17 9h3a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-3a2 2 0 0 1-2-2v-8a2 2 0 0 1 2-2z',
  folder: 'M4 20h16a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2z',
  cross: 'M18 6 6 18M6 6l12 12',
  person: 'M12 4a4 4 0 1 0 0 8a4 4 0 1 0 0-8zM5 21v-1a6 6 0 0 1 6-6h2a6 6 0 0 1 6 6v1',
  up: 'M18 15l-6-6-6 6',
  check: 'M20 6 9 17l-5-5',
  read: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7zM14 2v5h6M8 13h8M8 17h6',
  pin: 'M12 17v5M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1a2 2 0 0 0 0-4H8a2 2 0 0 0 0 4a1 1 0 0 1 1 1z',
  edit: 'M17 3a2.8 2.8 0 0 1 4 4L7.5 20.5 2 22l1.5-5.5zM14.5 5.5l4 4',
  write: 'M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7zM12 11v6M9 14h6',
  web: 'M12 2a10 10 0 1 0 0 20a10 10 0 1 0 0-20zM2 12h20M12 2a15 15 0 0 1 0 20a15 15 0 0 1 0-20',
  plan: 'M3 17l2 2 4-4M3 7l2 2 4-4M13 6h8M13 12h8M13 18h8',
  running: 'M12 2.5a9.5 9.5 0 1 0 9.5 9.5',
  failed: 'M8 2.5h8L21.5 8v8L16 21.5H8L2.5 16V8zM15 9l-6 6M9 9l6 6',
  tool: 'M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z',
} as const;

export type IconName = keyof typeof ICONS;

/** Decorative: the text beside it, or its button's label, says what it means. */
export function Icon({ name, size = 16, color }: { name: IconName; size?: number; color: string }) {
  return (
    <View pointerEvents="none" accessible={false} accessibilityElementsHidden importantForAccessibility="no-hide-descendants"
      style={{ width: size, height: size }}>
      <Svg width={size} height={size} viewBox="0 0 24 24" fill="none" stroke={color} strokeWidth={24 / 13}
        strokeLinecap="round" strokeLinejoin="round">
        <Path d={ICONS[name]} />
      </Svg>
    </View>
  );
}

const FUR = '#63351F';
const INK = '#291B22';

/** The app's mark (assets/art/otti.svg). */
export function Otter({ size = 32 }: { size?: number }) {
  const eye = (x: number) => (
    <G key={x}>
      <Circle cx={x} cy={-4} r={10} fill={INK} />
      <Circle cx={x - 2.9} cy={-7.7} r={2.8} fill="#FFFFFF" />
      <Ellipse cx={x < 0 ? -55 : 55} cy={18} rx={12} ry={5} fill="#F49A7B" />
    </G>
  );
  const ear = (x: number) => <G key={x}><Circle cx={x} cy={-44} r={22} fill={FUR} /><Circle cx={x} cy={-44} r={13} fill="#86492F" /></G>;
  return (
    <View pointerEvents="none" accessible={false} accessibilityElementsHidden importantForAccessibility="no-hide-descendants"
      style={{ width: size, height: size, borderRadius: size * 0.31, overflow: 'hidden' }}>
      <Svg width={size} height={size} viewBox="0 0 256 256">
        <Rect width={256} height={256} fill="#8DE6CA" />
        <G transform="translate(128 130) scale(1.02)" strokeLinecap="round" strokeLinejoin="round">
          {ear(-72)}{ear(72)}
          <Path d="M-108 10C-108 -42 -61 -79 0 -79S108 -42 108 10C108 57 60 79 0 79S-108 57 -108 10" fill={FUR} />
          <Path d="M-99 28Q-94 1 -58 8Q-29 17 0 9Q29 17 58 8Q94 1 99 28C103 91 -103 91 -99 28" fill="#FFE8C2" />
          {eye(-46)}{eye(46)}
          <Path d="M-16 14Q-16 7 0 7T16 14Q16 24 0 27Q-16 24 -16 14" fill={INK} />
          <Path d="M0 27v5q-11 13 -22 1M0 32q11 13 22 1M77 26l37 -7M78 36l33 7M-77 26l-37 -7M-78 36l-33 7" fill="none" stroke={INK} strokeWidth={4} />
        </G>
      </Svg>
    </View>
  );
}
