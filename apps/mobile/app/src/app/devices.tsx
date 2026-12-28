import { useRouter } from 'expo-router';
import { useEffect, useRef, useState } from 'react';
import { ScrollView, StyleSheet, View } from 'react-native';
import { strings } from '../strings';
import { useRing } from '../ring/context';
import type { Machine, MachineKind, Member } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { confirmFresh } from '../security/biometric';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { ThemedButton, ThemedText as Text } from '../ui/ThemedControls';
import { outcomeText } from '../ui/addMachine';
import { deviceConnection, hostStatus, toneColors, type Tone } from '../ui/hostStatus';
import { pendingText, removeBlocked, removeConfirmBody, runRemove } from '../ui/removeMachine';
import { StatusMark } from '../ui/StatusMark';
import { useBottomInset } from '../ui/useBottomInset';
import { usePull } from '../ui/usePull';
import { useRingOutcome } from '../ui/useRingOutcome';

/** A status in its tone's colour after a dot of the same colour, as on the Inbox. */
function Status({ label, tone, testID, suffix = '' }: { label: string; tone: Tone; testID?: string; suffix?: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const color = toneColors(palette)[tone];
  return <View style={styles.status}>
    <StatusMark tone={tone} dot testID={testID ? `${testID}-connecting` : undefined} />
    <Text testID={testID} style={[styles.shrink, { color }]}>{label}{suffix}</Text>
  </View>;
}

const kindRole: Record<MachineKind, Member['role']> = {
  computer: 'desktop', daemon: 'daemon', mobile: 'mobile',
};

export default function Devices() {
  const { client, snapshot, status, refresh } = useRing();
  const lock = useAppLock();
  const router = useRouter();
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const bottom = useBottomInset();
  const { refreshControl } = usePull();
  const d = strings.devices;
  // The machine whose confirm sheet is open, the one being removed, and the last message.
  const [confirm, setConfirm] = useState<Machine | null>(null);
  const [removing, setRemoving] = useState<string | null>(null);
  const [message, setMessage] = useState<{ id: string; text: string } | null>(null);
  const abort = useRef<AbortController | null>(null);
  const outcome = useRingOutcome(snapshot, client);
  const outcomeLine = outcome ? outcomeText(outcome) : null;

  // A removal in flight ends on lock and when the screen goes: its confirmation (JS) and the
  // native Ring change (`cancelApproval` cancels whichever runs; after a send it settles).
  const clientRef = useRef(client);
  clientRef.current = client;
  const cancelRemoval = () => {
    const ctl = abort.current;
    if (!ctl) return;
    abort.current = null;
    ctl.abort();
    clientRef.current.cancelApproval();
  };
  // The sheet closes on lock too.
  useEffect(() => {
    if (lock.locked) {
      setConfirm(null);
      cancelRemoval();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [lock.locked]);
  // eslint-disable-next-line react-hooks/exhaustive-deps
  useEffect(() => () => cancelRemoval(), []);

  const connected = snapshot.link.kind === 'connected';
  const openSheet = (m: Machine) => {
    if (lock.isLocked() || removing) return;
    const blocked = removeBlocked(snapshot.link);
    if (blocked) {
      // Not connected: no prompt and no call.
      setConfirm(null);
      setMessage({ id: m.enrollmentId, text: blocked });
      return;
    }
    setMessage(null);
    setConfirm(m);
  };
  const remove = async (m: Machine) => {
    if (removing) return;
    setConfirm(null);
    const ctl = new AbortController();
    abort.current = ctl;
    setRemoving(m.enrollmentId);
    const result = await runRemove({
      connected: () => client.snapshot().link.kind === 'connected',
      confirm: (signal) => confirmFresh(strings.biometric.promptRemove, signal),
      isLocked: () => lock.isLocked(),
      remove: () => client.removeMachine(m.enrollmentId),
    }, ctl.signal);
    if (abort.current === ctl) abort.current = null;
    if (ctl.signal.aborted) {
      setRemoving(null);
      return;
    }
    setRemoving(null);
    if (result.kind === 'message') {
      setMessage({ id: m.enrollmentId, text: result.text });
    } else if (result.kind === 'removed' && m.isMe) {
      // This phone left the Ring: Pair, without a notice.
      if (refresh().kind === 'unpaired') router.replace('/pair');
    }
  };

  const machines = snapshot.machines ?? [];
  const members = snapshot.members.length ? snapshot.members : snapshot.me ? [snapshot.me] : [];
  const relayUp = connected;
  const statusOf = (keys: string[], fallback: Member | undefined, own = false) => {
    // This phone's own row says nothing while it is not connected (the Relay row does).
    if (own && snapshot.link.kind !== 'connected') return null;
    const host = snapshot.hosts.find(h => keys.includes(h.member.signKey));
    if (host) return { st: hostStatus(host, snapshot.link), stale: host.stale };
    const member = fallback ?? snapshot.members.find(x => keys.includes(x.signKey));
    return member ? { st: deviceConnection(member, snapshot.link), stale: false } : null;
  };
  return <ScrollView testID="devices" refreshControl={refreshControl} style={{ backgroundColor: palette.bg }} contentContainerStyle={[{ padding: 16, gap: 16 }, bottom]} keyboardShouldPersistTaps="handled">
    {/* The native header already says "Your devices". */}
    {outcomeLine ? <Text testID="devices-outcome" accessibilityRole="alert">{outcomeLine}</Text> : null}
    {snapshot.pending ? <View style={styles.card}>
      <Text testID="devices-finishing">{pendingText(snapshot.pending)}</Text>
      <ThemedButton title={d.tryAgain} testID="devices-try-again" variant="secondary" onPress={() => client.checkPending()} />
    </View> : null}
    {machines.length > 0 ? machines.map(m => {
      const own = m.isMe;
      const s = statusOf(m.memberKeys, undefined, own);
      return <View key={m.enrollmentId} style={styles.card} testID={`devices-machine-${m.enrollmentId}`}>
        <Text style={{ fontWeight: '600', fontSize: 17 }}>{m.name}{own ? d.thisPhone : ''}</Text>
        <Text style={{ color: palette.text2 }}>{d.role[kindRole[m.kind]] ?? d.role.desktop}</Text>
        {s ? <Status testID={`devices-status-${m.name}`} label={s.st.label} tone={s.st.tone} suffix={s.stale ? d.lastKnown : ''} /> : null}
        {confirm?.enrollmentId === m.enrollmentId ? <View style={styles.sheet} testID="devices-remove-sheet">
          <Text accessibilityRole="header" style={{ fontWeight: '600' }}>{d.removeConfirmTitle(m.name)}</Text>
          <Text>{removeConfirmBody(m)}</Text>
          <ThemedButton title={d.remove} testID="devices-remove-confirm" variant="destructive" onPress={() => void remove(m)} />
          <ThemedButton title={d.cancel} testID="devices-remove-cancel" variant="secondary" onPress={() => setConfirm(null)} />
        </View> : removing === m.enrollmentId ? <Text testID="devices-removing">{d.removing}</Text>
          : <ThemedButton title={d.remove} testID={`devices-remove-${m.enrollmentId}`} variant="secondary"
            accessibilityLabel={`${d.remove} ${m.name}`} disabled={!!removing} onPress={() => openSheet(m)} />}
        {message?.id === m.enrollmentId ? <Text testID="devices-remove-message" accessibilityRole="alert" style={{ color: palette.danger }}>{message.text}</Text> : null}
      </View>;
    }) : members.map(member => {
      // A Ring without enrollment units (an older head): the members, read-only.
      const s = statusOf([member.signKey], member, member.isMe);
      return <View key={member.signKey} style={styles.card}>
        <Text style={{ fontWeight: '600', fontSize: 17 }}>{member.name}{member.isMe ? d.thisPhone : ''}</Text>
        <Text style={{ color: palette.text2 }}>{d.role[member.role] ?? d.role.desktop}</Text>
        {s ? <Status testID={`devices-status-${member.name}`} label={s.st.label} tone={s.st.tone} suffix={s.stale ? d.lastKnown : ''} /> : null}
      </View>;
    })}
    <ThemedButton title={d.addMachine} testID="devices-add-machine" variant="secondary" onPress={() => { if (!lock.isLocked()) router.push('/add-machine'); }} />
    {status.kind === 'paired' ? <Text>{d.keyStorage(strings.keys[status.protection])}</Text> : null}
    <Text accessibilityRole="header" style={styles.heading}>{d.relay}</Text>
    <Text selectable testID="devices-relay">{status.kind === 'paired' ? status.ring.relayUrl : d.relayUnavailable}</Text>
    <Status testID="devices-relay-status" label={relayUp ? d.relayConnected : d.relayNotConnected} tone={relayUp ? 'ok' : 'warn'} />
    <Text testID="devices-pair-another" style={{ color: palette.text2 }}>{d.pairAnother}</Text>
  </ScrollView>;
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  heading: { fontSize: 13, fontWeight: '600', color: palette.text2, textTransform: 'uppercase' },
  card: { padding: 16, borderRadius: 12, backgroundColor: palette.surface, gap: 6 },
  sheet: { gap: 8, marginTop: 8 },
  status: { flexDirection: 'row', alignItems: 'center', gap: 8 },
  shrink: { flexShrink: 1 },
});
