import * as Clipboard from 'expo-clipboard';
import { MONO } from '../theme/fonts';
import { memo, useContext, useMemo, useState } from 'react';
import { Linking, ScrollView, StyleSheet, View } from 'react-native';
import { useAppLock } from '../security/AppLockProvider';
import { useAppearance } from '../theme/AppearanceProvider';
import { useChatPreferences } from '../theme/ChatPreferencesProvider';
import { ThemedButton, ThemedText as Text } from './ThemedControls';
import { artifactLink, OpenArtifact } from './artifacts';
import { parseMarkdown, type Block, type Span } from './markdownSubset';

/** Only explicit web and email links; never app intents, files, credentials or script URLs. */
export function actionableLink(url: string): boolean {
  if (/[\s\u0000-\u001f\u007f]/.test(url)) return false;
  try {
    const parsed = new URL(url);
    return ((parsed.protocol === 'https:' || parsed.protocol === 'http:') && !!parsed.hostname && !parsed.username && !parsed.password)
      || (parsed.protocol === 'mailto:' && /^[^?@]+@[^?@]+(?:\?.*)?$/.test(parsed.pathname));
  } catch { return false; }
}

function Spans({ spans }: { spans: Span[] }) {
  const { palette } = useAppearance();
  const lock = useAppLock();
  const [failed, setFailed] = useState(false);
  const artifacts = useContext(OpenArtifact);
  return <>{spans.map((s, k) => {
    const artifact = s.kind === 'link' && artifacts ? artifactLink(s.url, artifacts.known) : null;
    if (s.kind === 'link' && artifact) {
      return <Text key={k} accessibilityRole="link" style={{ textDecorationLine: 'underline', color: palette.accentText }}
        onPress={() => { if (!lock.isLocked()) artifacts?.open(artifact); }}><Spans spans={s.label} /></Text>;
    }
    switch (s.kind) {
      case 'text': return s.text;
      case 'code': return <Text key={k} style={{ fontFamily: MONO, backgroundColor: palette.code }}>{s.text}</Text>;
      case 'bold': return <Text key={k} style={{ fontWeight: '700' }}><Spans spans={s.children} /></Text>;
      case 'italic': return <Text key={k} style={{ fontStyle: 'italic' }}><Spans spans={s.children} /></Text>;
      case 'link': return <Text key={k} accessibilityRole={actionableLink(s.url) ? 'link' : undefined}
        style={{ textDecorationLine: 'underline', color: actionableLink(s.url) ? palette.accentText : palette.text2 }}
        onPress={actionableLink(s.url) ? async () => {
          if (lock.isLocked()) return;
          try { await Linking.openURL(s.url); setFailed(false); } catch { setFailed(true); }
        } : undefined}>
        <Spans spans={s.label} />{s.url ? ` (${s.url})` : ''}{failed ? ' — Could not open link' : ''}
      </Text>;
    }
  })}</>;
}

function CodeBlock({ b }: { b: Extract<Block, { kind: 'code' }> }) {
  const { palette } = useAppearance();
  const { preferences } = useChatPreferences();
  const lock = useAppLock();
  const [copied, setCopied] = useState(false);
  const [failed, setFailed] = useState(false);
  const code = <Text selectable style={{ fontFamily: MONO, fontSize: 13, lineHeight: 19 }}>{b.text}</Text>;
  return <View style={{ backgroundColor: palette.code, borderRadius: 10, overflow: 'hidden' }}>
    <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between', paddingHorizontal: 12 }}>
      <Text style={{ color: palette.text2 }}>{b.lang ?? 'Code'}</Text>
      <ThemedButton title={failed ? 'Copy failed · Retry' : copied ? 'Copied' : 'Copy'} variant="secondary" onPress={async () => {
        if (lock.isLocked()) return;
        try { await Clipboard.setStringAsync(b.text); setCopied(true); setFailed(false); }
        catch { setFailed(true); }
      }} />
    </View>
    {preferences.wrapCode ? <View testID="code-wrapped" style={{ padding: 12 }}>{code}</View>
      : <ScrollView testID="code-horizontal" horizontal contentContainerStyle={{ padding: 12 }}>{code}</ScrollView>}
  </View>;
}

function BlockView({ b }: { b: Block }) {
  const { palette } = useAppearance();
  const text = { fontSize: 16, lineHeight: 24, color: palette.text };
  switch (b.kind) {
    case 'heading': return <Text selectable accessibilityRole="header" style={[text, { fontWeight: '700', fontSize: b.level <= 2 ? 20 : 17 }]}><Spans spans={b.spans} /></Text>;
    case 'paragraph': return <Text selectable style={text}><Spans spans={b.spans} /></Text>;
    case 'code': return <CodeBlock b={b} />;
    case 'list': return <View style={{ gap: 6 }}>{b.items.map((item, k) => {
      const first = item[0];
      const task = !b.ordered && first?.kind === 'text' ? /^\[([ xX])\]\s+/.exec(first.text) : null;
      const spans = task && first.kind === 'text' ? [{ ...first, text: first.text.slice(task[0].length) }, ...item.slice(1)] : item;
      return <View key={k} style={{ flexDirection: 'row', gap: 8 }}>
        <Text accessibilityLabel={task ? task[1] === ' ' ? 'Unchecked' : 'Checked' : undefined} style={text}>{task ? task[1] === ' ' ? '☐' : '☑' : b.ordered ? `${b.start + k}.` : '•'}</Text>
        <Text selectable style={[text, { flex: 1 }]}><Spans spans={spans} /></Text>
      </View>;
    })}</View>;
    case 'table': return <ScrollView horizontal testID="markdown-table"><View style={{ borderWidth: 1, borderColor: palette.border, borderRadius: 6 }}>
      {[b.headers, ...b.rows].map((row, index) => <View key={index} style={{ flexDirection: 'row', backgroundColor: index === 0 ? palette.surface2 : palette.surface }}>
        {row.map((cell, col) => <Text key={col} selectable style={[text, { width: 180, padding: 10, borderWidth: StyleSheet.hairlineWidth, borderColor: palette.border, fontWeight: index === 0 ? '600' : '400' }]}><Spans spans={cell} /></Text>)}
      </View>)}
    </View></ScrollView>;
    case 'quote': return <View style={{ borderLeftWidth: 3, borderLeftColor: palette.border, paddingLeft: 12, gap: 6 }}>{b.blocks.map((q, k) => <BlockView key={k} b={q} />)}</View>;
    case 'rule': return <View style={{ height: StyleSheet.hairlineWidth, backgroundColor: palette.border }} />;
  }
}

export const Markdown = memo(function Markdown({ text, testID }: { text: string; testID?: string }) {
  const parsed = useMemo(() => parseMarkdown(text), [text]);
  return <View testID={testID} style={{ gap: 10 }}>{parsed.map((b, k) => <BlockView key={k} b={b} />)}</View>;
});
