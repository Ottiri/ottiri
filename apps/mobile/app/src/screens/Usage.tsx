// Usage: the agent-subscription limits each computer last saw, one section
// per computer, one card per agent. Read when the screen opens, on pull to refresh, and every
// 30 s while it is shown and the app is in the foreground.
import { useState } from 'react';
import { RefreshControl, ScrollView, StyleSheet, View } from 'react-native';
import { strings } from '../strings';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import { ThemedButton, ThemedText as Text } from '../ui/ThemedControls';
import { hostUsageView, type BarView, type CardView, type HostUsageView } from '../ui/usage';
import { USAGE_POLL_MS, useAppActive, useFocused, useUsage } from '../ui/useUsage';
import { useBottomInset } from '../ui/useBottomInset';

export default function Usage({ now = Date.now }: { now?: () => number }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const bottom = useBottomInset();
  const focused = useFocused();
  const appActive = useAppActive();
  const { snapshot, readings, refresh } = useUsage({
    active: focused && appActive,
    pollMs: USAGE_POLL_MS,
    maxAgeMs: 0,
  });
  const [pulling, setPulling] = useState(false);
  const pull = async () => {
    setPulling(true);
    try {
      await refresh();
    } finally {
      setPulling(false);
    }
  };
  const t = now();
  const views = snapshot.hosts.map((h) => hostUsageView(h, snapshot.link, readings.get(h.member.signKey), t));
  return (
    <ScrollView
      testID="usage-screen"
      style={{ backgroundColor: palette.bg }}
      contentContainerStyle={[styles.root, bottom]}
      refreshControl={
        <RefreshControl
          refreshing={pulling}
          onRefresh={() => void pull()}
          tintColor={palette.accentText}
          colors={[palette.accent]}
          progressBackgroundColor={palette.surface}
        />
      }
    >
      <Text style={styles.hint}>{strings.usage.intro}</Text>
      {views.length === 0 ? <Text testID="usage-no-hosts">{strings.usage.noHosts}</Text> : null}
      {views.map((v) => (
        <HostSection key={v.hostKey} view={v} styles={styles} />
      ))}
      {views.length > 0 ? (
        <Text testID="usage-others" style={styles.hint}>
          {strings.usage.others}
        </Text>
      ) : null}
      {views.length > 0 ? (
        <ThemedButton
          testID="usage-refresh"
          title={strings.usage.refresh}
          variant="secondary"
          disabled={pulling}
          onPress={() => void pull()}
        />
      ) : null}
    </ScrollView>
  );
}

type Styles = ReturnType<typeof stylesFor>;

function HostSection({ view, styles }: { view: HostUsageView; styles: Styles }) {
  return (
    <View testID={`usage-host-${view.hostKey}`} style={styles.section}>
      <Text accessibilityRole="header" style={styles.heading}>
        {view.name}
      </Text>
      {view.notice ? (
        <Text testID={`usage-notice-${view.hostKey}`} style={styles.notice}>
          {view.notice}
        </Text>
      ) : null}
      {view.message ? (
        <Text testID={`usage-message-${view.hostKey}`} accessibilityLiveRegion="polite" style={styles.message}>
          {view.message}
        </Text>
      ) : null}
      {view.cards.map((c) => (
        <Card key={c.agent} hostKey={view.hostKey} card={c} styles={styles} />
      ))}
    </View>
  );
}

function Card({ hostKey, card, styles }: { hostKey: string; card: CardView; styles: Styles }) {
  const id = `usage-${hostKey}-${card.agent}`;
  const b = card.body;
  return (
    <View testID={id} style={styles.card}>
      <Text accessibilityRole="header" style={styles.cardTitle}>
        {card.title}
      </Text>
      {b.kind === 'message' ? (
        <Text testID={`${id}-message`} style={b.tone === 'warn' ? styles.warn : styles.body}>
          {b.text}
        </Text>
      ) : (
        <>
          {b.bars.map((bar) => (
            <Bar key={bar.key} id={`${id}-bar-${bar.key}`} bar={bar} styles={styles} />
          ))}
          {b.plan ? <Text style={styles.hint}>{b.plan}</Text> : null}
          <Text testID={`${id}-foot`} style={styles.hint}>
            {b.foot}
          </Text>
        </>
      )}
    </View>
  );
}

function Bar({ id, bar, styles }: { id: string; bar: BarView; styles: Styles }) {
  const { palette } = useAppearance();
  return (
    <View
      testID={id}
      accessible
      accessibilityRole={bar.fill === null ? 'text' : 'progressbar'}
      accessibilityLabel={bar.a11y}
      accessibilityValue={bar.fill === null ? undefined : { min: 0, max: 100, now: Math.round(bar.fill) }}
      style={styles.bar}
    >
      <View style={styles.barHead}>
        <Text style={styles.barLabel}>{bar.label}</Text>
        <Text testID={`${id}-value`} style={bar.high ? styles.barValueHigh : styles.barValue}>
          {bar.value}
        </Text>
      </View>
      {bar.fill === null ? null : (
        <View style={styles.track}>
          <View
            testID={`${id}-fill`}
            style={[styles.fill, { width: `${bar.fill}%`, backgroundColor: bar.high ? palette.danger : palette.accent }]}
          />
        </View>
      )}
      {bar.reset ? <Text style={styles.hint}>{bar.reset}</Text> : null}
    </View>
  );
}

const stylesFor = (palette: Palette) =>
  StyleSheet.create({
    root: { padding: 16, gap: 12 },
    section: { gap: 8, marginTop: 12 },
    heading: { fontSize: 13, fontWeight: '600', color: palette.text2, textTransform: 'uppercase' },
    notice: { color: palette.accentText, backgroundColor: palette.accentTint, padding: 8, borderRadius: 6 },
    message: { color: palette.text2, fontSize: 15, lineHeight: 21 },
    card: { borderRadius: 14, backgroundColor: palette.surface, padding: 16, gap: 12 },
    cardTitle: { fontSize: 17, fontWeight: '600' },
    body: { fontSize: 15, lineHeight: 21 },
    warn: { fontSize: 15, lineHeight: 21, color: palette.danger },
    bar: { gap: 6 },
    barHead: { flexDirection: 'row', flexWrap: 'wrap', justifyContent: 'space-between', columnGap: 12, rowGap: 2 },
    barLabel: { fontSize: 15, flexShrink: 1 },
    barValue: { fontSize: 15, fontWeight: '600' },
    barValueHigh: { fontSize: 15, fontWeight: '600', color: palette.danger },
    track: { height: 8, borderRadius: 4, backgroundColor: palette.surface2, overflow: 'hidden' },
    fill: { height: 8, borderRadius: 4 },
    hint: { color: palette.text2, fontSize: 13, lineHeight: 18 },
  });
