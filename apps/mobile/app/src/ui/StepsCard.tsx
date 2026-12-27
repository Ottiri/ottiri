// What an agent did between two of its texts: a card in the conversation. The rules are in steps.ts.
import { memo, useEffect, useState, type ReactNode } from 'react';
import { Pressable, StyleSheet, View } from 'react-native';
import { MONO } from '../theme/fonts';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import type { StepKind } from '../ring/types';
import { strings } from '../strings';
import { displayText } from './chat';
import { Icon, type IconName } from './Icon';
import {
  allKey, foldKey, groupOf, lasted, standWord, stepCause, stepCounts, stepDetail, stepWords, type Part, type Step,
} from './steps';
import { ThemedText as Text } from './ThemedControls';

const ICON: Record<StepKind, IconName> = {
  read: 'read', search: 'search', run: 'terminal', edit: 'edit', write: 'write', web: 'web', 'web-search': 'web',
  agent: 'agent', wait: 'running', plan: 'plan', question: 'question', other: 'tool',
};

/** `below`: what opens or closes is below the line that was pressed. */
export type Flip = (ids: string[], open: boolean, below: boolean) => void;

interface Shared {
  cwd: string;
  said: (id: string) => boolean | undefined;
  /** What nobody touched is open. */
  expand: boolean;
  flip: Flip;
}

export const StepsCard = memo(function StepsCard({ steps, ...shared }: { steps: Step[] } & Shared) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { head, shown } = groupOf(steps, shared.said, shared.expand);
  const w = strings.chat.steps;
  const close = (below: boolean) => shared.flip(steps.flatMap((s) => [foldKey(s.key), s.key]), false, below);
  const counts = head ? stepCounts(head.steps) : '';
  const failures = steps.filter((s) => s.stand === 'failed').length;
  return (
    <View style={styles.card}>
      {head ? (
        <Pressable
          testID={`chat-steps-${steps[0].key}`}
          accessibilityRole="button"
          accessibilityState={{ expanded: head.open }}
          accessibilityLabel={[w.number(head.done), counts, failures ? `${failures} ${w.failed.toLowerCase()}` : ''].filter(Boolean).join(', ')}
          onPress={() => (head.open ? close(true) : shared.flip([foldKey(steps[0].key)], true, true))}
          style={styles.row}
        >
          <Icon name={head.open ? 'chevron' : 'closed'} color={palette.text2} />
          <Icon name={head.working ? 'running' : 'check'} color={palette.text2} />
          <Text style={styles.line} numberOfLines={1}>
            <Text style={styles.verb}>{w.number(head.done)}</Text>
            {counts ? `  ${counts}` : ''}
          </Text>
        </Pressable>
      ) : null}
      {shown.map((s, n) => (
        <StepLine key={s.key} s={s} first={n === 0 && !head} {...shared} />
      ))}
      {head?.open ? (
        <Pressable
          testID={`chat-steps-close-${steps[0].key}`}
          accessibilityRole="button"
          onPress={() => close(false)}
          style={[styles.row, styles.parted]}
        >
          <Icon name="up" color={palette.text2} />
          <Text style={styles.line}>{w.close(steps.length)}</Text>
        </Pressable>
      ) : null}
    </View>
  );
});

function StepLine({ s, first, cwd, said, expand, flip }: { s: Step; first: boolean } & Shared) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const w = strings.chat.steps;
  const open = said(s.key) ?? expand;
  const { verb, target } = stepWords(s, cwd);
  const word = standWord(s.stand);
  const bad = s.stand === 'failed';
  const tint = bad ? palette.attention : s.stand === 'running' ? palette.progress : s.stand === 'asks' ? palette.attention : palette.text2;
  const cause = bad && !open ? stepCause(s) : null;
  const { added, removed } = s.told ?? {};
  return (
    <View style={[first ? null : styles.parted, bad ? styles.bad : null]}>
      <Pressable
        testID={`chat-tool-${s.key}`}
        accessibilityRole="button"
        accessibilityState={{ expanded: open }}
        accessibilityLabel={[word, `${verb} ${target}`.trim(), s.stand === 'asks' ? w.waits : '', cause].filter(Boolean).join('. ')}
        onPress={() => flip([s.key], !open, true)}
        style={styles.row}
      >
        <Icon name={open ? 'chevron' : 'closed'} color={palette.text2} />
        <Icon name={bad ? 'failed' : s.stand === 'running' ? 'running' : ICON[s.told?.kind ?? 'other']} color={tint} />
        {word ? (
          <Text testID={`chat-tool-state-${s.key}`} style={[styles.word, { color: tint }]}>
            {word}
          </Text>
        ) : null}
        <Text style={styles.line} numberOfLines={1}>
          {verb ? <Text style={styles.verb}>{verb} </Text> : null}
          {target}
        </Text>
        {added || removed ? (
          <Text style={styles.counts}>{[added ? `+${added}` : '', removed ? `−${removed}` : ''].filter(Boolean).join(' ')}</Text>
        ) : null}
        {s.stand === 'running' && s.atMs !== undefined ? <Elapsed since={s.atMs} /> : null}
        {s.stand === 'asks' ? <Text style={[styles.side, { color: palette.attention }]}>{w.waits}</Text> : null}
      </Pressable>
      {cause ? (
        <Text style={styles.cause} numberOfLines={2}>
          {cause}
        </Text>
      ) : null}
      {open ? <Opened s={s} cwd={cwd} said={said} flip={flip} /> : null}
    </View>
  );
}

function Elapsed({ since }: { since: number }) {
  const { palette } = useAppearance();
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, []);
  return (
    <Text accessible={false} style={[stylesFor(palette).side, { fontVariant: ['tabular-nums'] }]}>
      {lasted(now - since)}
    </Text>
  );
}

function Opened({ s, cwd, said, flip }: { s: Step } & Omit<Shared, 'expand'>) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const w = strings.chat.steps;
  const whole = said(allKey(s.key)) ?? false;
  const d = stepDetail(s, cwd, whole);
  const code = (text: string) => (
    <View style={styles.code}>
      <Text selectable style={styles.mono}>
        {text}
      </Text>
    </View>
  );
  const more = (p: Part | undefined): ReactNode =>
    p?.total ? (
      <Pressable
        testID={`chat-tool-all-${s.key}`}
        accessibilityRole="button"
        onPress={() => flip([allKey(s.key)], !whole, true)}
        style={styles.more}
      >
        <Text style={styles.moreText}>{whole ? strings.chat.showLess : w.showAll(p.total)}</Text>
      </Pressable>
    ) : null;
  return (
    <View testID={`chat-tool-detail-${s.key}`} style={styles.detail}>
      {d.about ? <Text selectable style={styles.note}>{d.about}</Text> : null}
      {d.paths ? <Text selectable style={styles.note}>{d.paths}</Text> : null}
      {d.command !== undefined ? code(d.command) : null}
      {d.fields?.map(({ label, value }, n) => (
        <View key={n} style={{ gap: 2 }}>
          {label ? <Text style={styles.label}>{label}</Text> : null}
          <Text selectable style={styles.mono}>{value}</Text>
        </View>
      ))}
      {d.change ? (
        <View style={[styles.code, { paddingHorizontal: 0 }]}>
          {d.change.lines.map((line, n) => (
            <Changed key={n} line={line} />
          ))}
        </View>
      ) : null}
      {more(d.change)}
      {d.result ? code(displayText(d.result.lines.join('\n'))) : null}
      {more(d.result)}
      {d.note ? <Text style={styles.note}>{d.note}</Text> : null}
      {d.truncated ? (
        <Text testID={`chat-truncated-${s.key}`} style={styles.note}>
          {w.leftOut}
        </Text>
      ) : null}
    </View>
  );
}

/** A line of a change. Its first character says what it is; `@` comes before a place. */
function Changed({ line }: { line: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const mark = line.charAt(0);
  const rest = line.slice(1);
  const place = mark === '@';
  const color = mark === '+' ? palette.successTint : mark === '-' ? palette.dangerTint : undefined;
  return (
    <Text selectable style={[styles.mono, styles.changed, place ? { color: palette.text2 } : null, color ? { backgroundColor: color } : null]}>
      {place ? rest || '…' : `${mark === '-' ? '−' : mark || ' '} ${rest}`}
    </Text>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  card: { borderWidth: 1, borderColor: palette.border, borderRadius: 10, overflow: 'hidden' },
  row: { minHeight: 48, flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 12, paddingVertical: 8 },
  parted: { borderTopWidth: StyleSheet.hairlineWidth, borderTopColor: palette.border },
  bad: { backgroundColor: palette.notice },
  line: { flex: 1, fontSize: 15, color: palette.text2 },
  verb: { fontWeight: '600', color: palette.text },
  word: { fontSize: 15, fontWeight: '600' },
  counts: { fontFamily: MONO, fontSize: 13, color: palette.text2 },
  side: { fontSize: 13, color: palette.text2 },
  cause: { paddingLeft: 60, paddingRight: 12, paddingBottom: 12, marginTop: -6, fontSize: 14, color: palette.text2 },
  detail: { paddingHorizontal: 12, paddingBottom: 12, gap: 8 },
  note: { fontSize: 14, color: palette.text2 },
  label: { fontSize: 13, fontWeight: '600', color: palette.text2 },
  code: { backgroundColor: palette.code, borderRadius: 8, padding: 10 },
  mono: { fontFamily: MONO, fontSize: 13, lineHeight: 19, color: palette.text },
  changed: { paddingHorizontal: 10 },
  more: { minHeight: 48, justifyContent: 'center', alignSelf: 'flex-start' },
  moreText: { fontSize: 15, fontWeight: '600', color: palette.accent },
});
