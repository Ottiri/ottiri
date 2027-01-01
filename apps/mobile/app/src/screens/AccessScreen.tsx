// Agent access for one agent Terminal: its access requests, Control, its
// Links, and the Links other Terminals hold to it. Every change goes through the controller
// (useAccessChange): an enabling one shows a sheet that names it and needs a fresh
// confirmation; taking access away needs only the unlocked app.
import { Stack } from 'expo-router';
import { useEffect, useState } from 'react';
import { Modal, Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useRing } from '../ring/context';
import type { AccessRequest, Host, Snapshot, Terminal } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import {
  accessAvailability,
  availabilityNote,
  grantOf,
  grantorLabel,
  linkTo,
  nameOfRef,
  outcomeLabel,
  requestView,
  sameHost,
  type Candidate,
  type RequestView,
} from '../ui/access';
import { relativeTime } from '../ui/inbox';
import { LinkTargetPicker } from '../ui/LinkTargetPicker';
import { terminalName } from '../ui/terminalName';
import { ThemedSwitch, ThemedText as Text } from '../ui/ThemedControls';
import { useAccessChange, type AccessController } from '../ui/useAccessChange';

const a = strings.access;

export function AccessScreen({ hostKey, id }: { hostKey: string; id: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { snapshot } = useRing();
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const t = host?.terminals.find((x) => x.id === id);
  const ctl = useAccessChange(hostKey, id);
  const { locked } = useAppLock();
  const av = accessAvailability(host, t);
  const note = availabilityNote(av);
  const title = a.screen.title(t ? terminalName(t) : '');
  // Rights only from a Host that projects them for a Mobile (term.rights.mobile); any other
  // shows only its note.
  const show = !!host && !!t && !!host.features?.rightsEdit && (av === 'enabled' || av === 'offline');
  return (
    <View style={styles.screen}>
      <Stack.Screen options={{ title }} />
      <ScrollView contentContainerStyle={styles.content}>
        {note ? (
          <Text testID="access-note" style={styles.note}>
            {note}
          </Text>
        ) : null}
        {ctl.pending ? (
          <Text testID="access-pending" accessibilityLiveRegion="polite" style={styles.pending}>
            {a.pending}
          </Text>
        ) : null}
        {ctl.error ? (
          <Text testID="access-error" accessibilityLiveRegion="polite" style={styles.error}>
            {ctl.error}
          </Text>
        ) : null}
        {show ? <Sections host={host} t={t} snapshot={snapshot} ctl={ctl} editable={av === 'enabled'} locked={locked} /> : null}
      </ScrollView>
      <ConfirmSheet ctl={ctl} locked={locked} />
    </View>
  );
}

function Sections({
  host,
  t,
  snapshot,
  ctl,
  editable,
  locked,
}: {
  host: Host;
  t: Terminal;
  snapshot: Snapshot;
  ctl: AccessController;
  editable: boolean;
  locked: boolean;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [picker, setPicker] = useState<{ mode: 'add' } | { mode: 'grant'; req: RequestView; answer: boolean } | null>(null);
  // Answer prompts for a Link grant: off unless the person turns it on.
  const [answers, setAnswers] = useState<Record<string, boolean>>({});
  // The App lock closes the picker and forgets what it was for.
  useEffect(() => {
    if (locked) {
      setPicker(null);
    }
  }, [locked]);
  const r = t.rights;
  const holder = terminalName(t);
  const busy = !editable || ctl.phase !== 'idle' || ctl.pending !== null;
  const time = (ms: number) => relativeTime(ms, Date.now());
  const requests = [...(r?.requests ?? [])].sort((x, y) => y.atMs - x.atMs);
  const name = (terminal: string) => nameOfRef({ terminal }, host, snapshot);

  const grant = (req: RequestView, target?: Candidate) => {
    const answer = answers[req.id] ?? false;
    const change = grantOf(req, target?.terminal.id, answer);
    const targetId = change.op === 'grant' ? change.target : undefined;
    ctl.start(change, {
      holder,
      target: target ? target.name : targetId ? name(targetId) : undefined,
      existing: targetId !== undefined && !!linkTo(r, targetId, host),
      control: req.kind.kind === 'control',
    });
  };

  const onPick = (c: Candidate) => {
    const p = picker;
    setPicker(null);
    if (!p) {
      return;
    }
    if (p.mode === 'add') {
      ctl.start({ op: 'link-add', target: c.terminal.id, answerPrompts: false }, { holder, target: c.name });
    } else {
      grant(p.req, c);
    }
  };

  return (
    <View style={styles.sections}>
      {/* Requests */}
      <Text accessibilityRole="header" style={styles.heading}>
        {a.requests.heading}
      </Text>
      {requests.length === 0 && (r?.answered.length ?? 0) === 0 ? <Text style={styles.muted}>{a.requests.empty}</Text> : null}
      {requests.map((q: AccessRequest) => {
        const v = requestView(q, host, t, snapshot, time);
        return (
          <View key={q.id} testID={`access-request-${q.id}`} style={styles.card}>
            <Text style={styles.rowTitle}>{v.title}</Text>
            {v.lines.map((l) => (
              <Text key={l} style={styles.small}>
                {l}
              </Text>
            ))}
            {q.right.kind === 'link' ? (
              <View style={styles.switchRow}>
                <Text style={styles.rowText}>{a.grant.confirm.answerToggle}</Text>
                <ThemedSwitch
                  testID={`access-request-answer-${q.id}`}
                  accessibilityLabel={a.grant.confirm.answerToggle}
                  value={answers[q.id] ?? false}
                  disabled={busy}
                  onValueChange={(on) => setAnswers((m) => ({ ...m, [q.id]: on }))}
                />
              </View>
            ) : null}
            <View style={styles.actions}>
              {!v.givable ? null : v.needsTarget ? (
                <Action
                  testID={`access-request-pick-${q.id}`}
                  label={a.request.pickTarget}
                  disabled={busy}
                  onPress={() => setPicker({ mode: 'grant', req: v, answer: answers[q.id] ?? false })}
                />
              ) : (
                <Action testID={`access-request-grant-${q.id}`} label={a.request.grant} disabled={busy} onPress={() => grant(v)} />
              )}
              <Action
                testID={`access-request-decline-${q.id}`}
                label={a.request.decline}
                disabled={busy}
                onPress={() => ctl.start({ op: 'decline', request: q.id }, { holder })}
              />
            </View>
          </View>
        );
      })}
      {(r?.answered ?? []).map((q) => {
        const v = requestView({ id: q.id, right: q.right, atMs: q.atMs }, host, t, snapshot, time);
        return (
          <View key={q.id} testID={`access-answered-${q.id}`} style={styles.row}>
            <Text style={styles.rowText}>{v.title}</Text>
            <Text style={styles.small}>{a.request.state[q.state]}</Text>
            {outcomeLabel(q.outcome) ? (
              <Text testID={`access-answered-outcome-${q.id}`} style={styles.small}>
                {outcomeLabel(q.outcome)}
              </Text>
            ) : null}
          </View>
        );
      })}

      {/* Control */}
      <View style={styles.switchRow}>
        <Text style={styles.rowTitle}>{a.control.label}</Text>
        <ThemedSwitch
          testID="access-control"
          accessibilityLabel={a.control.label}
          value={r?.control ?? false}
          disabled={busy}
          onValueChange={(on) => ctl.start({ op: 'control', on }, { holder })}
        />
      </View>
      <Text style={styles.small}>{a.control.desc}</Text>

      {/* The agent that started it */}
      {t.startedBy === undefined ? null : (
        <View testID="access-started-by" style={styles.row}>
          <Text accessibilityRole="header" style={styles.heading}>{a.started.heading}</Text>
          <Text style={styles.rowTitle}>{t.startedBy || a.started.gone}</Text>
          {t.managed ? <Text style={styles.small}>{a.started.managed}</Text> : null}
        </View>
      )}
      {t.answered?.length ? (
        <View testID="access-answered-by-manager" style={styles.row}>
          <Text accessibilityRole="header" style={styles.heading}>{a.started.answered}</Text>
          {t.answered.map((x, i) => (
            <View key={i}>
              <Text style={styles.rowText}>{x.answer}</Text>
              <Text style={styles.small}>{x.question}</Text>
            </View>
          ))}
        </View>
      ) : null}

      {/* Links */}
      <Text accessibilityRole="header" style={styles.heading}>
        {a.links.heading}
      </Text>
      <Text style={styles.small}>{a.links.desc}</Text>
      {(r?.links.length ?? 0) === 0 ? <Text style={styles.muted}>{a.links.empty}</Text> : null}
      {(r?.links ?? []).map((l) => {
        const local = sameHost(l.target, host);
        const target = nameOfRef(l.target, host, snapshot);
        const id = l.target.terminal;
        return (
          <View key={`${l.target.host ?? ''}/${id}`} testID={`access-link-${id}`} style={styles.card}>
            <Text style={styles.rowTitle}>{target}</Text>
            <Text style={styles.small}>{grantorLabel(l, host, snapshot)}</Text>
            <View style={styles.switchRow}>
              <Text style={styles.rowText}>{a.link.answer.label}</Text>
              <ThemedSwitch
                testID={`access-link-answer-${id}`}
                accessibilityLabel={a.link.answer.label}
                value={l.answerPrompts}
                disabled={busy || !local}
                onValueChange={(on) => ctl.start({ op: 'link-set-answer', target: id, answerPrompts: on }, { holder, target })}
              />
            </View>
            {local ? (
              <Action
                testID={`access-link-remove-${id}`}
                label={a.link.remove}
                disabled={busy}
                onPress={() => ctl.start({ op: 'link-remove', target: id }, { holder, target })}
              />
            ) : (
              <Text style={styles.small}>{a.inbound.disabled.otherHost}</Text>
            )}
          </View>
        );
      })}
      <Action testID="access-link-add" label={a.links.add} disabled={busy} onPress={() => setPicker({ mode: 'add' })} />

      {/* Inbound */}
      <Text accessibilityRole="header" style={styles.heading}>
        {a.inbound.heading}
      </Text>
      <Text style={styles.small}>{a.inbound.desc}</Text>
      {(r?.inbound.length ?? 0) === 0 ? <Text style={styles.muted}>{a.inbound.empty}</Text> : null}
      {(r?.inbound ?? []).map((l) => {
        const local = sameHost(l.holder, host);
        const other = nameOfRef(l.holder, host, snapshot);
        const hid = l.holder.terminal;
        // An inbound Link is the other Terminal's Link: changed as its rights.
        return (
          <View key={`${l.holder.host ?? ''}/${hid}`} testID={`access-inbound-${hid}`} style={styles.card}>
            <Text style={styles.rowTitle}>{other}</Text>
            <Text style={styles.small}>{grantorLabel(l, host, snapshot)}</Text>
            <View style={styles.switchRow}>
              <Text style={styles.rowText}>{a.link.answer.label}</Text>
              <ThemedSwitch
                testID={`access-inbound-answer-${hid}`}
                accessibilityLabel={a.link.answer.label}
                value={l.answerPrompts}
                disabled={busy || !local}
                onValueChange={(on) =>
                  ctl.start({ op: 'link-set-answer', target: t.id, answerPrompts: on }, { holder: other, target: holder }, hid)
                }
              />
            </View>
            {local ? (
              <Action
                testID={`access-inbound-remove-${hid}`}
                label={a.link.remove}
                disabled={busy}
                onPress={() => ctl.start({ op: 'link-remove', target: t.id }, { holder: other, target: holder }, hid)}
              />
            ) : (
              <Text style={styles.small}>{a.inbound.disabled.otherHost}</Text>
            )}
          </View>
        );
      })}

      {picker && !locked ? (
        <LinkTargetPicker
          visible={!locked}
          mode={picker.mode}
          holderHost={host}
          holder={t}
          snapshot={snapshot}
          onPick={onPick}
          onClose={() => setPicker(null)}
        />
      ) : null}
    </View>
  );
}

function Action({ label, onPress, disabled, testID }: { label: string; onPress: () => void; disabled?: boolean; testID: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  return (
    <Pressable
      testID={testID}
      accessibilityRole="button"
      accessibilityState={{ disabled: !!disabled }}
      disabled={disabled}
      onPress={onPress}
      style={[styles.action, disabled ? styles.disabled : null]}
    >
      <Text style={styles.link}>{label}</Text>
    </Pressable>
  );
}

/** The confirmation sheet of an enabling change: it names the change; OK asks for the confirmation. */
function ConfirmSheet({ ctl, locked }: { ctl: AccessController; locked: boolean }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  // Hidden straight from the lock state (the controller also closes it on lock).
  const s = locked ? null : ctl.sheet;
  const token = s?.token;
  return (
    <Modal visible={!!s} transparent animationType="fade" onRequestClose={ctl.cancel}>
      <View style={styles.scrim}>
        {s ? (
          <View testID="access-confirm" style={styles.sheet}>
            <Text accessibilityRole="header" style={styles.sheetTitle}>
              {s.text.title}
            </Text>
            <Text testID="access-confirm-body" style={styles.body}>
              {s.text.body}
            </Text>
            <Pressable
              testID="access-confirm-ok"
              accessibilityRole="button"
              disabled={ctl.phase !== 'sheet'}
              onPress={() => token !== undefined && ctl.confirm(token)}
              style={[styles.okButton, ctl.phase !== 'sheet' ? styles.disabled : null]}
            >
              <Text style={styles.okText}>{s.text.ok}</Text>
            </Pressable>
            <Pressable
              testID="access-confirm-cancel"
              accessibilityRole="button"
              disabled={ctl.phase !== 'sheet'}
              onPress={ctl.cancel}
              style={styles.action}
            >
              <Text style={styles.link}>{strings.biometric.cancel}</Text>
            </Pressable>
          </View>
        ) : null}
      </View>
    </Modal>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    screen: { flex: 1, backgroundColor: palette.bg },
    content: { padding: 16, gap: 8 },
    sections: { gap: 8 },
    note: { color: palette.text2, fontSize: 14 },
    pending: { color: palette.text2, fontSize: 14 },
    error: { color: palette.danger, fontSize: 14 },
    heading: { color: palette.text, fontSize: 17, fontWeight: '600', marginTop: 16 },
    card: { gap: 4, padding: 12, borderRadius: 10, backgroundColor: palette.surface },
    row: { gap: 2, paddingVertical: 6 },
    rowTitle: { color: palette.text, fontSize: 15, fontWeight: '600', flexShrink: 1 },
    rowText: { color: palette.text, fontSize: 15, flexShrink: 1 },
    small: { color: palette.text2, fontSize: 13 },
    muted: { color: palette.text2, fontSize: 14 },
    switchRow: { flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', gap: 12, minHeight: 48 },
    actions: { flexDirection: 'row', gap: 16 },
    action: { minHeight: 44, justifyContent: 'center' },
    disabled: { opacity: 0.4 },
    link: { color: palette.accentText, fontSize: 15, fontWeight: '600' },
    scrim: { flex: 1, justifyContent: 'flex-end', backgroundColor: palette.scrim },
    sheet: { backgroundColor: palette.surface, borderTopLeftRadius: 16, borderTopRightRadius: 16, padding: 16, gap: 10 },
    sheetTitle: { color: palette.text, fontSize: 17, fontWeight: '600' },
    body: { color: palette.text, fontSize: 15, lineHeight: 21 },
    okButton: { minHeight: 48, borderRadius: 10, alignItems: 'center', justifyContent: 'center', backgroundColor: palette.accent },
    okText: { color: palette.onAccent, fontSize: 16, fontWeight: '600' },
  });
