import { ChatPreferencesProvider } from '../theme/ChatPreferencesProvider';
import { DarkTheme, DefaultTheme, Stack, ThemeProvider, type Theme } from 'expo-router';
import { useEffect, useMemo } from 'react';
import { Platform } from 'react-native';
import * as SystemUI from 'expo-system-ui';
import { StatusBar } from 'expo-status-bar';
import { PushProvider } from '../push/PushProvider';
import { PushTapRouter } from '../push/PushTapRouter';
import { AppLockProvider } from '../security/AppLockProvider';
import { strings } from '../strings';
import { GatewayProvider } from '../gateway/GatewayProvider';
import { AppearanceProvider, useAppearance } from '../theme/AppearanceProvider';
import { RingProvider, StatusRouter } from './context';
import { SANS } from '../theme/fonts';
import { OverviewProvider } from '../ui/OverviewProvider';
import type { RingClient } from './types';

/**
 * The app's root: the Ring, status routing, notification taps, the gateway and push, the App
 * lock and the screens under it. Push and taps sit outside the lock: they render nothing, and
 * a tap navigates under the cover.
 */
export function RingLayout({ client }: { client: RingClient }) {
  return <AppearanceProvider><ChatPreferencesProvider><ThemedRingLayout client={client} /></ChatPreferencesProvider></AppearanceProvider>;
}

function ThemedRingLayout({ client }: { client: RingClient }) {
  const { mode, palette } = useAppearance();
  const theme = useMemo<Theme>(() => ({
    ...(mode === 'dark' ? DarkTheme : DefaultTheme),
    colors: {
      primary: palette.accentText, background: palette.bg, card: palette.bar,
      text: palette.text, border: palette.border, notification: palette.danger,
    },
  }), [mode, palette]);
  useEffect(() => { void SystemUI.setBackgroundColorAsync(palette.bg); }, [palette]);
  return (
    <ThemeProvider value={theme}>
      <RingProvider client={client}>
        <StatusBar style={mode === 'dark' ? 'light' : 'dark'} />
        <StatusRouter />
        <PushTapRouter />
        <GatewayProvider>
          <PushProvider>
            <AppLockProvider>
              <OverviewProvider>
              <Stack screenOptions={{
                headerBackButtonDisplayMode: 'minimal',
                headerStyle: { backgroundColor: palette.bar }, headerTitleStyle: { color: palette.text, fontFamily: SANS, fontWeight: '600' },
                headerTintColor: palette.accentText, contentStyle: { backgroundColor: palette.bg },
                // iOS: the status bar follows <StatusBar> above (expo-status-bar, which needs
                // UIViewControllerBasedStatusBarAppearance NO, Expo's default). A per-screen
                // style there needs YES, so react-native-screens logs an error (a red LogBox
                // in debug builds) and changes nothing. Android takes it per screen.
                ...(Platform.OS === 'android' ? { statusBarStyle: mode === 'dark' ? 'light' : 'dark' } : {}),
              }}>
              <Stack.Screen name="index" options={{ headerShown: false }} />
              <Stack.Screen name="pair" options={{ title: strings.pair.title }} />
              <Stack.Screen name="(tabs)" options={{ headerShown: false }} />
              <Stack.Screen name="recover" options={{ title: strings.recover.title }} />
              <Stack.Screen name="new" options={{ title: strings.newChat.title }} />
              <Stack.Screen name="terminal/[host]/[id]" options={{ title: '' }} />
              <Stack.Screen name="terminal/[host]/[id]/raw" options={{ title: '' }} />
              <Stack.Screen name="project/[host]" options={{ title: strings.pastSessions.title }} />
              <Stack.Screen name="devices" options={{ title: strings.devices.title }} />
              <Stack.Screen name="add-machine" options={{ title: strings.addMachine.title }} />
              <Stack.Screen name="projects" options={{ title: strings.projects.title }} />
              <Stack.Screen name="settings" options={{ title: strings.settings.title }} />
              <Stack.Screen name="about" options={{ title: strings.about.title }} />
              <Stack.Screen name="licences" options={{ title: strings.about.licences }} />
              <Stack.Screen name="help" options={{ title: strings.help.title }} />
              <Stack.Screen name="notifications" options={{ title: 'Notifications' }} />
              <Stack.Screen name="app-lock" options={{ title: 'App lock' }} />
              <Stack.Screen name="appearance" options={{ title: strings.appearance.title }} />
              <Stack.Screen name="usage" options={{ title: strings.usage.title }} />
              </Stack>
              </OverviewProvider>
            </AppLockProvider>
          </PushProvider>
        </GatewayProvider>
      </RingProvider>
    </ThemeProvider>
  );
}
