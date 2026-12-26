import * as Application from 'expo-application';
import * as Clipboard from 'expo-clipboard';
import { useRouter } from 'expo-router';
import { useState } from 'react';
import { Linking, ScrollView, View } from 'react-native';
import { PRIVACY_URL } from '../gateway/config';
import { usePush } from '../push/PushProvider';
import { useRing } from '../ring/context';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import { diagnosticText } from '../ui/diagnostics';
import { Otter } from '../ui/Icon';
import { ThemedButton, ThemedText as Text } from '../ui/ThemedControls';
import { useBottomInset } from '../ui/useBottomInset';

export default function About() {
  const { snapshot, status } = useRing();
  const offered = usePush()?.offered === true;
  const lock = useAppLock();
  const router = useRouter();
  const { palette } = useAppearance();
  const bottom = useBottomInset();
  const [message, setMessage] = useState('');
  const a = strings.about;
  const version = Application.nativeApplicationVersion ?? a.unknown;
  const build = Application.nativeBuildVersion ?? a.unknown;
  const heading = { fontSize: 16, fontWeight: '600' } as const;
  const muted = { color: palette.text2, fontSize: 14, lineHeight: 20 } as const;
  const copy = async (text: string, done: string) => {
    if (lock.isLocked()) return;
    try { await Clipboard.setStringAsync(text); setMessage(done); } catch { setMessage(a.copyFailed); }
  };
  const open = async (url: string) => {
    if (lock.isLocked()) return;
    try { await Linking.openURL(url); } catch { setMessage(a.openFailed); }
  };
  return <ScrollView style={{ backgroundColor: palette.bg }} contentContainerStyle={[{ padding: 20, gap: 14 }, bottom]}>
    <View style={{ flexDirection: 'row', alignItems: 'center', gap: 14 }}>
      <Otter size={56} />
      <View style={{ flex: 1, gap: 2 }}>
        <Text style={{ fontSize: 22, fontWeight: '700' }}>{strings.appName}</Text>
        <Text testID="about-version" style={muted}>{a.version(version, build)}</Text>
      </View>
    </View>
    <Text style={muted}>{a.tagline}</Text>
    <Text accessibilityRole="header" style={heading}>{a.connection}</Text>
    <Text selectable style={muted}>{status.kind === 'paired' ? status.ring.relayUrl : a.noRelay}</Text>
    <Text style={muted}>{a.relay(snapshot.link.kind === 'connected' ? a.connected : a.notConnected)}</Text>
    {snapshot.hosts.map((h) => <View key={h.member.signKey} style={{ gap: 2 }}>
      <Text>{h.member.name}{h.stale ? ` · ${a.lastKnown}` : ''}</Text>
      <Text style={muted}>{h.daemon ? a.hostVersion(h.daemon.version, h.daemon.protocol) : a.hostUnknown}</Text>
    </View>)}
    <Text accessibilityRole="header" style={heading}>{a.privacy}</Text>
    <Text style={muted}>{a.privacyBody(offered)}</Text>
    {PRIVACY_URL ? <ThemedButton title={a.privacyLink} variant="secondary" onPress={() => void open(PRIVACY_URL!)} /> : null}
    <Text accessibilityRole="header" style={heading}>{a.licences}</Text>
    <Text style={muted}>{a.licencesDetail}</Text>
    <ThemedButton testID="about-licences" title={a.licences} variant="secondary" onPress={() => { if (!lock.isLocked()) router.push('/licences'); }} />
    <Text accessibilityRole="header" style={heading}>{a.diagnostics}</Text>
    <Text style={muted}>{a.diagnosticsBody}</Text>
    <ThemedButton title={a.copyDiagnostics} variant="secondary"
      onPress={() => void copy(diagnosticText(snapshot, version, build), a.diagnosticsCopied)} />
    {snapshot.supportId ? <>
      <Text accessibilityRole="header" style={heading}>{a.supportId}</Text>
      <Text style={muted}>{a.supportIdBody}</Text>
      <ThemedButton testID="about-copy-support-id" title={a.copySupportId} variant="secondary"
        onPress={() => void copy(snapshot.supportId!, a.supportIdCopied)} />
    </> : null}
    {message ? <Text accessibilityLiveRegion="polite">{message}</Text> : null}
  </ScrollView>;
}
