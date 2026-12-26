export type AppearanceMode = 'light' | 'dark';

// Ottiri's colours. Dark is the prototype's palette and the native desktop's Theme (theme.slint);
// they have no light one, so light keeps the same hues at a contrast that is readable on white.
// Use text2 for secondary labels; text3 is decorative, not body text.
export const light = {
  bg: '#F3F7F4', surface: '#FFFFFF', surface2: '#E4ECE8', bar: '#FAFDFB', text: '#14201F', text2: '#4F625F', text3: '#7D8F8B',
  border: '#D0DBD6', accent: '#1C7A5E', onAccent: '#FFFFFF', accentText: '#17684F', accentTint: '#D5EFE4',
  success: '#17684F', successTint: '#D5EFE4', danger: '#AD3527', dangerTint: '#FBE6E2', code: '#EAF0ED',
  userBubble: '#D5EFE4', userText: '#14201F', kw: '#8A5200', num: '#5B45B0',
  // The states of a session: it needs you, it works, it is ready.
  attention: '#8A5200', progress: '#5B45B0', ready: '#17684F',
  notice: '#FBF0DC', noticeBorder: '#E5C998', noticeText: '#6B4100',
  /** What the agent said last, on a card. */
  said: '#33443F', cardLine: '#DDE6E1', pressedBorder: '#8FA39C',
  dock: '#E4ECE8', dockBorder: '#D0DBD6', dockPill: '#F7FAF8', dockPillBorder: '#C6D3CD', dockOn: '#C9ECDC', dockOnText: '#102A23', dockOff: '#4F625F',
  scrim: 'rgba(8,16,15,0.5)', shadow: '#000000', switchThumb: '#FFFFFF', switchOn: '#1C7A5E',
  // Agent access marks and the access-request group.
  access: '#5B45B0',
} as const;

export type Palette = { readonly [K in keyof typeof light]: string };

export const dark: Palette = {
  bg: '#101718', surface: '#172021', surface2: '#202C2D', bar: '#141D1E', text: '#EDF3EE', text2: '#A8B8B6', text3: '#7D8F8C',
  border: '#324040', accent: '#89E2C2', onAccent: '#0B3328', accentText: '#89E2C2', accentTint: '#203B34',
  success: '#89E2C2', successTint: '#203B34', danger: '#FFA69A', dangerTint: '#3A2523', code: '#0D1414',
  userBubble: '#203B34', userText: '#EDF3EE', kw: '#FFCA84', num: '#C5B7F9',
  attention: '#FFCA84', progress: '#C5B7F9', ready: '#89E2C2',
  notice: '#302A20', noticeBorder: '#5C4931', noticeText: '#FFCA84',
  said: '#CAD7D4', cardLine: '#2B3839', pressedBorder: '#536462',
  dock: '#0B1011', dockBorder: '#293535', dockPill: '#1A2325', dockPillBorder: '#364345', dockOn: '#C9ECDC', dockOnText: '#102A23', dockOff: '#C0CFCB',
  scrim: 'rgba(0,0,0,0.6)', shadow: '#000000', switchThumb: '#FFFFFF', switchOn: '#3F9478',
  access: '#C5B7F9',
};

export const palettes: Record<AppearanceMode, Palette> = { light, dark };
