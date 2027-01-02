// Settings. Notifications: which Agent Status changes push, the OS permission and the
// Hosts that cannot push. The App lock's timeout: a shorter one saves at once; a longer one
// (the lock asks less often) needs a fresh confirmation by the owner first.
import { useRouter } from 'expo-router';
import { NavigationIcon } from '../ui/NavigationIcon';
import { useEffect, useRef, useState } from 'react';
import { Platform, Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { usePush } from '../push/PushProvider';
import { anyTrigger, type Enrollment, type PushStatus } from '../push/manager';
import { useRing } from '../ring/context';
import type { PushTriggers, Snapshot } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { confirmFresh, unlockMethod, type UnlockMethod } from '../security/biometric';
import { strings } from '../strings';
import { useGateway } from '../gateway/GatewayProvider';
import { notificationsNeedHosted, ringAccess } from '../ui/ringAccess';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { ThemedButton, ThemedSwitch, ThemedText as Text, minimumTarget, useTextSizeKey } from '../ui/ThemedControls';
import { useBottomInset } from '../ui/useBottomInset';
import { usageSummary } from '../ui/usage';
import { useAppActive, useFocused, useUsage } from '../ui/useUsage';

/** The timeouts offered, in seconds (no "off": ADR-0004 counts on the lock). */
export const LOCK_CHOICES = [0, 60, 300, 900, 3600] as const;

export function lockLabel(s: number): string {
  const a = strings.settings.appLock;
  if (s === 0) {
    return a.immediately;
  }
  return s === 3600 ? a.hour : a.minutes(s / 60);
}

/**
 * The Notifications row of Settings. "Registered" is not claimed while the Relay limits the
 * Ring: nothing arrives then, whatever this phone registered.
 */
export function notificationRowText(status: PushStatus | null, snapshot: Snapshot, nowMs: number, offered = true): string {
  const t = strings.settings;
  if (!offered) {
    return t.notifications.notYet;
  }
  if (!status) {
    return t.notificationsUnknown;
  }
  const told = notificationStatus(status.enrollment);
  if (told) {
    return told;
  }
  if (status.enrollment !== 'active' || status.permission !== 'granted') {
    return t.notificationsNotRegistered;
  }
  return notificationsNeedHosted(snapshot, nowMs) ? t.notifications.relayLimited : t.notificationsRegistered;
}

/** The status line for an enrollment state; `null`: none (it is working, or not set up yet). */
export function notificationStatus(e: Enrollment): string | null {
  const n = strings.settings.notifications;
  switch (e) {
    case 'permission-off':
      return n.permissionOff;
    case 'needs-access':
      return n.needsAccess;
    case 'unavailable':
      return n.unavailable;
    case 'error':
      return n.error;
    default:
      return null;
  }
}

/** The triggers, the OS permission, and the Hosts that send no notifications. */
export function NotificationsSection() {
  const { client, snapshot } = useRing();
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const lock = useAppLock();
  const push = usePush();
  const [triggers, setTriggers] = useState<PushTriggers>(() => client.pushState().triggers);
  const [words, setWords] = useState(() => client.pushState().agentWords !== false);
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  const n = strings.settings.notifications;
  const status = push?.status ?? null;
  const permission = status?.permission;

  const toggle = async (key: keyof PushTriggers, on: boolean) => {
    if (saving || lock.isLocked()) {
      return;
    }
    const next = { ...triggers, [key]: on };
    const wasOff = !anyTrigger(triggers);
    setSaving(true);
    setFailed(false);
    try {
      await client.setPushTriggers(next);
      setTriggers(next);
      // From all off to something on: register again now.
      void push?.refresh(wasOff && anyTrigger(next));
    } catch {
      setFailed(true);
    } finally {
      setSaving(false);
    }
  };

  const toggleWords = async (on: boolean) => {
    if (saving || lock.isLocked()) {
      return;
    }
    setSaving(true);
    setFailed(false);
    try {
      await client.setAgentWords(on);
      setWords(on);
    } catch {
      setFailed(true);
    } finally {
      setSaving(false);
    }
  };

  // Registered, but through a Relay that limits the Ring nothing arrives: say what is missing.
  const line = status
    ? notificationStatus(status.enrollment) ??
      (status.enrollment === 'active' && notificationsNeedHosted(snapshot, Date.now()) ? n.relayLimited : null)
    : null;
  const noPush = snapshot.hosts.filter((h) => h.push?.kind === 'unsupported');
  const refused = snapshot.hosts.filter((h) => h.push?.kind === 'failed');
  if (push && !push.offered) {
    return (
      <View style={styles.firstSection}>
        <Text style={styles.heading}>{n.heading}</Text>
        <Text testID="push-status">{n.notYet}</Text>
        <Text style={styles.hint}>{n.notYetHint}</Text>
      </View>
    );
  }
  return (
    <View style={styles.firstSection}>
      <Text style={styles.heading}>{n.heading}</Text>
      <View style={styles.switchRow}>
        <Text style={styles.rowText}>{n.needsYou}</Text>
        <ThemedSwitch
          testID="push-needs-you"
          accessibilityLabel={n.needsYou}
          value={triggers.needsYou}
          disabled={saving}
          onValueChange={(v) => void toggle('needsYou', v)}
        />
      </View>
      <View style={styles.switchRow}>
        <Text style={styles.rowText}>{n.finished}</Text>
        <ThemedSwitch
          testID="push-finished"
          accessibilityLabel={n.finished}
          value={triggers.finished}
          disabled={saving}
          onValueChange={(v) => void toggle('finished', v)}
        />
      </View>
      <View style={styles.switchRow}>
        <Text style={styles.rowText}>{n.asksAccess.label}</Text>
        <ThemedSwitch
          testID="push-asks-access"
          accessibilityLabel={n.asksAccess.label}
          accessibilityHint={n.asksAccess.hint}
          value={triggers.asksAccess !== false}
          disabled={saving}
          onValueChange={(v) => void toggle('asksAccess', v)}
        />
      </View>
      <Text style={styles.hint}>{n.asksAccess.hint}</Text>
      <View style={styles.switchRow}>
        <Text style={styles.rowText}>{n.agentWords.label}</Text>
        <ThemedSwitch
          testID="push-agent-words"
          accessibilityLabel={n.agentWords.label}
          accessibilityHint={n.agentWords.hint}
          value={words}
          disabled={saving || !anyTrigger(triggers)}
          onValueChange={(v) => void toggleWords(v)}
        />
      </View>
      <Text style={styles.hint}>{n.agentWords.hint}</Text>
      {failed ? (
        <Text testID="push-save-failed" style={styles.error}>
          {n.saveFailed}
        </Text>
      ) : null}
      <Text style={styles.hint}>{n.hint}</Text>
      {line ? <Text testID="push-status">{line}</Text> : null}
      {push?.available && permission === 'undetermined' ? (
        <Pressable
          testID="push-allow"
          accessibilityRole="button"
          onPress={() => {
            if (!lock.isLocked()) {
              void push.requestPermission();
            }
          }}
          style={styles.row}
        >
          <Text style={styles.link}>{n.allow}</Text>
        </Pressable>
      ) : null}
      {push?.available && permission === 'denied' ? (
        <Pressable
          testID="push-open-settings"
          accessibilityRole="button"
          onPress={() => push.openSettings()}
          style={styles.row}
        >
          <Text style={styles.link}>{n.openSettings}</Text>
        </Pressable>
      ) : null}
      {noPush.map((h) => (
        <Text key={`np-${h.member.signKey}`} testID={`push-host-unsupported-${h.member.signKey}`} style={styles.hint}>
          {n.hostNoPush(h.member.name)}
        </Text>
      ))}
      {refused.map((h) => (
        <Text key={`nf-${h.member.signKey}`} testID={`push-host-failed-${h.member.signKey}`} style={styles.hint}>
          {n.hostFailed(h.member.name)}
        </Text>
      ))}
      <Text style={styles.hint}>{n.lockScreen}</Text>
    </View>
  );
}

/**
 * Whether the Ring has access to Ottiri's Relay. Access is set up on a computer; here one can
 * only ask again whether it is there. The words are plain text: no price, no code, no link.
 */
function RingAccessSection() {
  const { snapshot } = useRing();
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const lock = useAppLock();
  const gateway = useGateway();
  const t = strings.ringAccess;
  const model = ringAccess(snapshot, Date.now(), gateway?.state.notice);
  const checking = !!gateway?.state.checking;
  return (
    <>
      <Text accessibilityRole="header" style={[styles.heading, styles.afterSection]}>{t.heading}</Text>
      <View style={[styles.group, styles.access]}>
        <Text testID="settings-access-status" style={styles.rowText}>{model.status}</Text>
        {model.detail ? <Text testID="settings-access-detail" style={styles.detail}>{model.detail}</Text> : null}
        {model.notice ? <Text testID="settings-access-notice" accessibilityLiveRegion="polite" style={styles.detail}>{model.notice}</Text> : null}
        {model.canCheck && !model.ok && gateway ? (
          <ThemedButton
            testID="settings-access-check"
            title={checking ? t.checking : t.check}
            variant="secondary"
            disabled={checking}
            onPress={() => { if (!lock.isLocked()) void gateway.controller.check(lock.isLocked); }}
          />
        ) : null}
      </View>
    </>
  );
}

export function AppLockSettings() {
  const bottom = useBottomInset();
  const { palette, preference } = useAppearance();
  const styles = stylesFor(palette);
  const router = useRouter();
  const lock = useAppLock();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const abort = useRef<AbortController | null>(null);
  useEffect(() => () => abort.current?.abort(), []);
  const [method, setMethod] = useState<UnlockMethod | null>(null);
  useEffect(() => {
    let live = true;
    void unlockMethod().then((m) => { if (live) setMethod(m); });
    return () => { live = false; };
  }, []);

  const choose = async (s: number) => {
    if (busy || s === lock.afterS || lock.isLocked()) {
      return;
    }
    setBusy(true);
    setError(null);
    try {
      if (s > lock.afterS) {
        const a = new AbortController();
        abort.current = a;
        const c = await confirmFresh(strings.settings.appLock.confirmLonger, a.signal);
        abort.current = null;
        if (c !== 'confirmed') {
          if (c === 'no-credential') {
            setError(strings.settings.appLock.noScreenLock);
          } else if (c === 'failed' || c === 'unavailable') {
            setError(strings.appLock.failed);
          }
          return;
        }
      }
      await lock.setAfter(s);
    } catch {
      setError(strings.settings.appLock.saveFailed);
    } finally {
      setBusy(false);
    }
  };

  const unlockCaption = method ? strings.settings.appLock.unlocksWith[Platform.OS === 'ios' ? 'ios' : 'android'][method] : undefined;
  return (
    <ScrollView style={{ backgroundColor: palette.bg }} contentContainerStyle={[styles.root, bottom]}>
      <Text style={[styles.heading, styles.afterSection]}>{strings.settings.appLock.heading}</Text>
      {lock.noScreenLock ? (
        <Text testID="settings-no-screen-lock" style={styles.notice}>
          {strings.settings.appLock.noScreenLock}
        </Text>
      ) : null}
      {unlockCaption && !lock.noScreenLock ? (
        <Text testID="settings-unlock-method" style={styles.hint}>
          {unlockCaption}
        </Text>
      ) : null}
      <Text style={styles.label}>{strings.settings.appLock.after}</Text>
      <View accessibilityRole="radiogroup">
        {LOCK_CHOICES.map((s) => {
          const selected = s === lock.afterS;
          return (
            <Pressable
              key={s}
              testID={`lock-after-${s}`}
              accessibilityRole="radio"
              accessibilityState={{ checked: selected, disabled: busy }}
              disabled={busy}
              onPress={() => void choose(s)}
              style={styles.row}
            >
              {/* A standard radio: a ring, with a dot inside when chosen. */}
              <View testID={`lock-after-${s}-radio`} style={[styles.radio, selected ? styles.radioOn : null]}>
                {selected ? <View testID={`lock-after-${s}-dot`} style={styles.radioDot} /> : null}
              </View>
              <Text style={styles.rowText}>{lockLabel(s)}</Text>
            </Pressable>
          );
        })}
      </View>
      {error ? (
        <Text testID="settings-error" style={styles.error}>
          {error}
        </Text>
      ) : null}
      <Text style={styles.hint}>{strings.settings.appLock.hint}</Text>
    </ScrollView>
  );
}

/** Each Settings row's icon, in the app's colour: never a grey that reads as disabled. */
const ICONS = {
  '/devices': { name: { ios: 'desktopcomputer', android: 'devices' } },
  '/notifications': { name: { ios: 'bell', android: 'notifications' } },
  '/appearance': { name: { ios: 'circle.lefthalf.filled', android: 'contrast' } },
  '/app-lock': { name: { ios: 'lock', android: 'lock' } },
  '/usage': { name: { ios: 'chart.bar', android: 'data_usage' } },
  '/help': { name: { ios: 'questionmark.circle', android: 'help' } },
  '/about': { name: { ios: 'info.circle', android: 'info' } },
} as const;

export default function Settings() {
  const { palette, preference } = useAppearance();
  const styles = stylesFor(palette);
  const router = useRouter();
  const lock = useAppLock();
  const bottom = useBottomInset();
  const textSize = useTextSizeKey();
  const push = usePush();
  const { snapshot: ringSnapshot } = useRing();
  const t = strings.settings;
  const notificationLine = notificationRowText(push?.status ?? null, ringSnapshot, Date.now(), push?.offered);
  const focused = useFocused();
  const appActive = useAppActive();
  // Read once when Settings shows (a reading younger than a minute is kept): no polling here.
  const usage = useUsage({ active: focused && appActive, pollMs: null, maxAgeMs: 60_000 });
  const usageLine = usageSummary(
    usage.snapshot.hosts.map((h) => ({ ready: h.session.kind === 'ready', reading: usage.readings.get(h.member.signKey) })),
    Date.now(),
  );
  // Rows grow with the text: no fixed height; the title wraps, the detail keeps two lines.
  const row = (title: string, route: keyof typeof ICONS, detail?: string, id?: string) => <Pressable
    testID={id} accessibilityRole="button" onPress={() => { if (!lock.isLocked()) router.push(route); }}
    style={[styles.row, styles.cardRow, { borderBottomWidth: StyleSheet.hairlineWidth, borderBottomColor: palette.border }]}>
    <View accessibilityElementsHidden importantForAccessibility="no-hide-descendants"
      style={styles.icon}>
      <NavigationIcon name={ICONS[route].name} size={20} tintColor={palette.accentText} />
    </View>
    <View style={styles.rowBody}><Text style={styles.rowText}>{title}</Text>
      {detail ? <Text testID={id === 'settings-appearance-open' ? 'settings-appearance-summary' : id === 'settings-usage-open' ? 'settings-usage-summary' : `${id}-detail`}
        numberOfLines={2} ellipsizeMode="tail" style={styles.detail}>{detail}</Text> : null}</View>
    <Text style={styles.link}>›</Text>
  </Pressable>;
  return <ScrollView key={textSize} testID="settings-list" style={{ backgroundColor: palette.bg }} contentContainerStyle={[styles.root, bottom]}>
    <Text accessibilityRole="header" style={styles.heading}>{t.connectedDevices}</Text>
    <View style={styles.group}>{row(t.devices, '/devices', t.devicesDetail, 'settings-devices-open')}</View>
    <Text accessibilityRole="header" style={[styles.heading, styles.afterSection]}>{t.preferences}</Text>
    <View style={styles.group}>
    {row(t.notificationsRow, '/notifications', notificationLine, 'settings-notifications-open')}
    {row(strings.appearance.title, '/appearance', strings.appearance[preference], 'settings-appearance-open')}
    {row(t.appLockRow, '/app-lock', lockLabel(lock.afterS), 'settings-lock-open')}
    </View>
    <Text accessibilityRole="header" style={[styles.heading, styles.afterSection]}>{strings.usage.heading}</Text>
    <View style={styles.group}>{row(strings.usage.settingsRow, '/usage', usageLine, 'settings-usage-open')}</View>
    <RingAccessSection />
    <Text accessibilityRole="header" style={[styles.heading, styles.afterSection]}>{t.support}</Text>
    <View style={styles.group}>
    {row(t.help, '/help', undefined, 'settings-help-open')}
    {row(t.about, '/about', undefined, 'settings-about-open')}
    </View>
  </ScrollView>;
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { padding: 16, gap: 8 },
  group: { borderRadius: 11, overflow: 'hidden', borderWidth: 1, borderColor: palette.border, backgroundColor: palette.surface },
  heading: { fontSize: 11, letterSpacing: 1.25, fontWeight: '600', color: palette.text2, textTransform: 'uppercase' },
  label: { fontSize: 16, fontWeight: '600', marginTop: 8 },
  row: { minHeight: minimumTarget(), flexDirection: 'row', alignItems: 'center', gap: 12, paddingVertical: 12 },
  radio: { width: 22, height: 22, borderRadius: 11, borderWidth: 2, borderColor: palette.text2, alignItems: 'center', justifyContent: 'center' },
  radioOn: { borderColor: palette.accentText },
  radioDot: { width: 10, height: 10, borderRadius: 5, backgroundColor: palette.accentText },
  rowText: { fontSize: 16, flexShrink: 1 },
  rowBody: { flex: 1, gap: 2 },
  detail: { color: palette.text2, fontSize: 13 },
  cardRow: { backgroundColor: palette.surface, paddingHorizontal: 14 },
  access: { padding: 14, gap: 8 },
  icon: { width: 32, height: 32, borderRadius: 8, backgroundColor: palette.surface2, alignItems: 'center', justifyContent: 'center' },
  hint: { color: palette.text2, fontSize: 13, lineHeight: 18, marginTop: 8 },
  notice: { color: palette.accentText, backgroundColor: palette.accentTint, padding: 8, borderRadius: 6 },
  error: { color: palette.danger },
  section: { gap: 8, marginTop: 24 },
  afterSection: { marginTop: 24 },
  firstSection: { gap: 8 },
  switchRow: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 12, paddingVertical: 8 },
  link: { flexShrink: 1, fontSize: 16, color: palette.accentText },
});
