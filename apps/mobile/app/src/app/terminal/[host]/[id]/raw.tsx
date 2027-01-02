import { DirectKeyboard, type DirectHandle } from '../../../../terminal/DirectKeyboard';
import { MONO } from '../../../../theme/fonts';
import { useNativeInsertion } from '../../../../ui/useNativeInsertion';
import { useAcknowledgeInsertion } from '../../../../ui/useTerminalAction';
import { minimumTarget, useTextSizeKey } from '../../../../ui/ThemedControls';
import { ThemedText as Text, ThemedTextInput as TextInput } from '../../../../ui/ThemedControls';
import type { TextInput as NativeTextInput } from 'react-native';
import { useAppearance } from '../../../../theme/AppearanceProvider';
import type { Palette } from '../../../../theme/palette';
import { Stack, useLocalSearchParams, useRouter } from 'expo-router';
import { useEffect, useRef, useState } from 'react';
import { Keyboard, Pressable, ScrollView, StyleSheet, View } from 'react-native';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { WebView, type WebViewNavigation } from 'react-native-webview';
import { useRing } from '../../../../ring/context';
import { useAppLock } from '../../../../security/AppLockProvider';
import type { Terminal } from '../../../../ring/types';
import { strings } from '../../../../strings';
import { supportsTerminalView } from '../../../../terminal/caps';
import { TERMINAL_HTML } from '../../../../terminal/html.generated';
import { KEY_BAR, keysHiddenRight, type KeyName } from '../../../../terminal/keys';
import { useLiveTerminal, type LiveView } from '../../../../terminal/useLiveTerminal';
import { chatMode } from '../../../../ui/chat';
import { findTerminal } from '../../../../ui/inbox';
import { terminalName } from '../../../../ui/terminalName';
import { TerminalHeader, TerminalTitle } from '../../../../ui/TerminalHeader';
import { HostNotice } from '../../../../ui/HostNotice';
import { hostStatus } from '../../../../ui/hostStatus';
import { StatusMark } from '../../../../ui/StatusMark';
import { NewArtifact } from '../../../../ui/NewArtifact';
import { artifactRoute, chatRoute } from '../../../../ui/routes';
import { TerminalActions } from '../../../../ui/TerminalActions';
import { TerminalDisplay, TerminalDisplayPanel, TerminalDisplayProvider } from '../../../../ui/TerminalDisplay';
import { useKeyboardOverlap } from '../../../../ui/useKeyboardOverlap';
import { useReadWhileOpen } from '../../../../ui/useReadWhileOpen';

const one = (v: string | string[] | undefined): string => (Array.isArray(v) ? (v[0] ?? '') : (v ?? ''));

/**
 * The page never navigates: only its own inline document (`about:blank`) loads. With the
 * whitelist at `*`, react-native-webview never hands a URL to the system (Linking); every
 * other load is refused here (plan A9).
 */
export function allowLoad(req: Pick<WebViewNavigation, 'url'>): boolean {
  return req.url === 'about:blank';
}

/**
 * An opened agent Terminal: its Terminal View. xterm.js in a WebView only shows the
 * Terminal; typing goes through a native compose field (sent with Enter on submit, so the
 * keyboard's suggestions and IME never reach the Terminal half-done) and the key bar.
 */
export default function TerminalViewScreen() {
  const params = useLocalSearchParams<{ host: string; id: string }>();
  const hostKey = one(params.host);
  const id = one(params.id);
  return (
    <TerminalDisplayProvider key={`${hostKey}/${id}`}>
      <TerminalView hostKey={hostKey} id={id} />
    </TerminalDisplayProvider>
  );
}

function TerminalView({ hostKey, id }: { hostKey: string; id: string }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const { snapshot } = useRing();
  const router = useRouter();
  const insets = useSafeAreaInsets();
  const found = findTerminal(snapshot, hostKey, id);
  const host = snapshot.hosts.find((h) => h.member.signKey === hostKey);
  const last = useRef<Terminal | null>(null);
  if (found) {
    last.current = found.terminal;
  }
  const t = found?.terminal ?? last.current;
  const supported = supportsTerminalView(host);
  const compose = useRef<NativeTextInput>(null);
  const appLock = useAppLock();
  useReadWhileOpen(hostKey, id, t);
  const direct = useRef<DirectHandle>(null);
  const [composing, setComposing] = useState(false);
  const [responder, setResponder] = useState(false);
  const modeEpoch = useRef(0);
  const renderedMode = modeEpoch.current;
  const focusKeyboard = () => {
    if (appLock.isLocked()) return;
    if (composing) compose.current?.focus();
    else direct.current?.focus();
  };
  const hideKeyboard = () => {
    direct.current?.blur();
    compose.current?.blur();
    Keyboard.dismiss();
  };
  const live = useLiveTerminal(hostKey, id, supported, focusKeyboard, (artifact, guess) => {
    if (guess && !found?.terminal.artifacts?.some((one) => one.id === artifact)) return false;
    router.push(artifactRoute(hostKey, id, artifact) as never);
    return true;
  });
  const { viewport, measureViewport, overlap, keyboardVisible } = useKeyboardOverlap();
  // iOS does not re-measure these labels when the text size changes while the screen is open
  // (they clipped mid-word): they are rebuilt for the new size. The terminal page is not.
  const textSize = useTextSizeKey();
  // IME submit and Send can both reference the same render. Invalidate the
  // draft synchronously on edit or successful enqueue, even before React paints.
  const [revision, setRevision] = useState({ text: '' });
  const [invalidDraft, setInvalidDraft] = useState(false);
  const currentDraft = useRef(revision);
  const draft = revision.text;
  const setDraft = (text: string) => {
    setInvalidDraft(false);
    currentDraft.current = { text };
    setRevision(currentDraft.current);
  };
  const acknowledge = useAcknowledgeInsertion(hostKey, id);
  const onNativeChange = useNativeInsertion(draft, compose, setDraft, () => { if (live.state.kind === 'live' && live.exitCode === null) acknowledge(); });
  const off = (live.state.kind !== 'live' && !live.keeping) || live.measuring || live.exitCode !== null || appLock.locked;
  // Under the App lock's cover nothing is typed: the field lets go of the keyboard.
  useEffect(() => {
    if (appLock.locked) {
      compose.current?.blur();
      Keyboard.dismiss();
    }
  }, [appLock.locked]);
  const pressedDraft = useRef<typeof revision | null>(null);
  // An empty revision has no text to distinguish a second native callback.
  // Coalesce only overlapping Send/IME events for this frame, never two taps
  // on the same control or explicit Enter keys from the key bar.
  const sentBy = useRef<'button' | 'ime' | null>(null);
  const submit = (source: typeof revision, via: 'button' | 'ime') => {
    if (!composing || renderedMode !== modeEpoch.current || currentDraft.current !== source || appLock.isLocked()) return;
    if (!source.text && sentBy.current && sentBy.current !== via) return;
    if (/[\p{Cc}\p{Cs}\u2028\u2029]/u.test(source.text)) {
      setInvalidDraft(true);
      return;
    }
    if (live.send(source.text)) {
      sentBy.current = via;
      requestAnimationFrame(() => { sentBy.current = null; });
      setDraft('');
    }
  };

  const title = t ? terminalName(t) : '';
  const hasChat = !!t && chatMode(host, t) === 'chat';
  const toChat = hasChat ? () => router.replace(chatRoute(hostKey, id) as never) : undefined;

  // No common protocol version: the notice says what to update instead of "connecting".
  const needsUpdate = host?.session.kind === 'needs-update';
  const banner = !supported || needsUpdate ? null : bannerText(live);

  return (
    <View ref={viewport} onLayout={measureViewport} testID="terminal-viewport" style={[styles.root, {
      paddingBottom: keyboardVisible ? overlap : insets.bottom,
      paddingLeft: insets.left, paddingRight: insets.right,
    }]}>
      <Stack.Screen
        options={{
          title,
          headerTitle: ({ children }) => <TerminalTitle>{children}</TerminalTitle>,
          headerRight: () => (
            <View key={textSize} style={styles.headerRight}>
              {toChat ? (
                <Pressable testID="terminal-to-chat" style={styles.headerButton} accessibilityRole="button" onPress={toChat}>
                  <Text style={styles.headerButtonText}>{strings.terminalView.toChat}</Text>
                </Pressable>
              ) : null}
              <TerminalActions hostKey={hostKey} terminalId={id} />
            </View>
          ),
        }}
      />
      {t && host ? (
        <TerminalHeader key={textSize} terminal={t} host={host.member.name} />
      ) : null}
      {needsUpdate && host ? <HostNotice host={host} link={snapshot.link} /> : null}
      {banner ? (
        <View style={styles.bannerRow}>
          {/* Waiting because the Host is being connected, not for the Terminal's own stream. */}
          {banner === strings.terminalView.waiting && host && hostStatus(host, snapshot.link).tone === 'busy'
            ? <StatusMark tone="busy" color={palette.accentText} testID="terminal-banner-connecting" /> : null}
          <Text testID="terminal-banner" style={styles.bannerText}>
            {banner}
          </Text>
        </View>
      ) : null}
      <NewArtifact hostKey={hostKey} id={id} list={found?.terminal.artifacts} />
      {supported ? (
        <>
          <View style={styles.term}>
            <WebView
              key={live.pageKey}
              ref={live.page as never}
              onLoadStart={live.onPageLoadStart}
              onContentProcessDidTerminate={live.onPageProcessLost}
              onRenderProcessGone={live.onPageProcessLost}
              testID="terminal-webview"
              accessibilityLabel={strings.terminalView.a11y}
              source={{ html: TERMINAL_HTML }}
              originWhitelist={['*']}
              onShouldStartLoadWithRequest={allowLoad}
              setSupportMultipleWindows={false}
              javaScriptCanOpenWindowsAutomatically={false}
              allowFileAccess={false}
              allowFileAccessFromFileURLs={false}
              allowUniversalAccessFromFileURLs={false}
              incognito
              cacheEnabled={false}
              thirdPartyCookiesEnabled={false}
              setBuiltInZoomControls={false}
              overScrollMode="never"
              style={styles.web}
              onMessage={live.onMessage}
            />
            {!live.pageReady && !banner ? (
              <View pointerEvents="none" style={styles.loading} testID="terminal-page-loading">
                <Text style={styles.muted}>{strings.terminalView.loading}</Text>
              </View>
            ) : null}
            <TerminalDisplayPanel />
          </View>
          {live.typed?.kind === 'lost' ? (
            <Text testID="terminal-typing-lost" style={styles.notice} accessibilityLiveRegion="polite">
              {strings.terminalView.typingLost(live.typed.why, live.typed.part)}
            </Text>
          ) : live.notConnected ? (
            <Text testID="terminal-not-connected" style={styles.notice}>
              {strings.terminalView.notConnected}
            </Text>
          ) : null}
          {invalidDraft && composing ? <Text style={styles.notice}>{strings.terminalView.singleLine}</Text> : null}
          <View style={styles.compose}>
            {composing ? <>
            <TextInput
              ref={compose}
              testID="terminal-compose"
              editable={!appLock.locked}
              onFocus={() => { setResponder(true); live.typing(true); }}
              onBlur={() => { setResponder(false); live.typing(false); }}
              style={styles.input}
              value={draft}
              onChange={onNativeChange.onChange}
              onChangeText={onNativeChange.onChangeText}
              onSubmitEditing={event => {
                // The IME can commit its final character before React paints.
                // A late event for already-sent text must not send a bare Enter.
                const text = event?.nativeEvent.text;
                if (text === undefined) submit(revision, 'ime');
                else if (text === currentDraft.current.text) submit(currentDraft.current, 'ime');
              }}
              submitBehavior="submit"
              returnKeyType="send"
              placeholder={strings.terminalView.composePlaceholder}
              placeholderTextColor={palette.text2}
              autoCapitalize="none"
              accessibilityLabel={strings.terminalView.composePlaceholder}
            />
            <Pressable
              key={textSize}
              testID="terminal-send"
              accessibilityRole="button"
              accessibilityLabel={strings.terminalView.send}
              accessibilityState={{ disabled: off }}
              onPressIn={() => { pressedDraft.current = currentDraft.current; }}
              onPress={() => {
                const source = pressedDraft.current ?? revision;
                pressedDraft.current = null;
                submit(source, 'button');
              }}
              style={[styles.send, off ? styles.keyOff : null]}
            >
              <Text style={styles.sendText}>{strings.terminalView.send}</Text>
            </Pressable>
            </> : (
              <DirectKeyboard
                key={`${snapshot.ringId}/${live.inputEpoch}/${live.pageKey}`}
                live={live} handle={direct} onFocusChange={setResponder}
                completion={host?.features?.completionAttention ? t?.completionAttention?.completionId : undefined}
                enabled={!off && !!found && t?.exitCode === undefined}
              />
            )}
            <Pressable testID="terminal-compose-mode" accessibilityRole="button" style={styles.mode}
              accessibilityHint={composing ? strings.terminalView.directHint : strings.terminalView.composeHint}
              onPress={() => {
                // A native submit can arrive synchronously while resigning.
                modeEpoch.current++;
                pressedDraft.current = null;
                setResponder(false);
                hideKeyboard();
                live.typing(false);
                setComposing(!composing);
              }}>
              <Text style={{ color: palette.accentText }}>{composing ? strings.terminalView.typeDirect : strings.terminalView.compose}</Text>
            </Pressable>
          </View>
          <KeyBar key={textSize} live={live} off={off} keyboard={responder || keyboardVisible}
            toggleKeyboard={responder || keyboardVisible ? hideKeyboard : focusKeyboard} />
        </>
      ) : (
        <Text testID="terminal-unsupported" style={styles.note}>
          {strings.terminalView.unsupported}
        </Text>
      )}
    </View>
  );
}

function bannerText(live: LiveView): string | null {
  if (live.exitCode !== null) {
    return strings.terminalView.ended(live.exitCode);
  }
  switch (live.state.kind) {
    case 'waiting':
      return live.typed?.kind === 'kept' ? strings.terminalView.typingKept : strings.terminalView.waiting;
    case 'unsupported':
      return strings.terminalView.unsupported;
    case 'refused':
      return strings.terminalView.refused(live.state.reason);
    case 'gone':
      return strings.terminalView.gone;
    default:
      return null;
  }
}

const label = (k: KeyName): string => (strings.keyBar as unknown as Record<string, string>)[k] ?? k;

function KeyBar({
  live,
  off,
  keyboard,
  toggleKeyboard,
}: {
  live: LiveView;
  off: boolean;
  keyboard: boolean;
  toggleKeyboard(): void;
}) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [content, setContent] = useState(0);
  const [view, setView] = useState(0);
  const [x, setX] = useState(0);
  const more = keysHiddenRight(content, view, x);
  return (
    <View style={styles.bar} accessibilityLabel={strings.keyBar.a11y}>
      <Pressable
        testID="key-keyboard"
        accessibilityRole="button"
        accessibilityLabel={keyboard ? strings.keyBar.keyboardHide : strings.keyBar.keyboardShow}
        onPress={toggleKeyboard}
        style={styles.key}
      >
        <Text style={styles.keyText}>⌨</Text>
      </Pressable>
      <TerminalDisplay size={live.size} history={live.history} onDisplay={live.display} onHistory={live.browse} />
      {/* One scrolling row; a fade at the right edge shows that more keys follow. */}
      <View style={styles.keysWrap}>
      <ScrollView
        testID="key-bar-keys"
        horizontal
        showsHorizontalScrollIndicator={false}
        keyboardShouldPersistTaps="always"
        contentContainerStyle={styles.keys}
        onLayout={(e) => setView(e.nativeEvent.layout.width)}
        onContentSizeChange={(w) => setContent(w)}
        onScroll={(e) => setX(e.nativeEvent.contentOffset.x)}
        scrollEventThrottle={32}
      >
        {KEY_BAR.map((k) => (
          <Pressable
            key={k}
            testID={`key-${k}`}
            accessibilityRole="button"
            accessibilityLabel={strings.keyBar.keyA11y[k] ?? label(k)}
            accessibilityState={{ disabled: off }}
            onPress={() => live.pressKey(k)}
            style={[styles.key, off ? styles.keyOff : null]}
          >
            <Text style={styles.keyText}>{label(k)}</Text>
          </Pressable>
        ))}
      </ScrollView>
      {more ? (
        <View testID="key-bar-more" pointerEvents="none" accessible={false} style={styles.fade}>
          {FADE.map((o) => <View key={o} style={[styles.fadeStep, { opacity: o }]} />)}
        </View>
      ) : null}
      </View>
    </View>
  );
}

/** A stepped fade into the bar's colour (no gradient library). */
const FADE = [0.15, 0.3, 0.45, 0.6, 0.75, 0.9];

const stylesFor = (palette: Palette) => StyleSheet.create({
  root: { flex: 1, backgroundColor: palette.code },
  header: { paddingHorizontal: 16, paddingVertical: 6, backgroundColor: palette.surface },
  headerRight: { flexDirection: 'row', alignItems: 'center' },
  headerButton: { minHeight: 48, paddingHorizontal: 8, justifyContent: 'center', alignItems: 'center' },
  headerButtonText: { color: palette.accent, fontSize: 16 },
  muted: { color: palette.text2 },
  bannerRow: { flexDirection: 'row', alignItems: 'center', gap: 8, paddingHorizontal: 16, paddingVertical: 12, backgroundColor: palette.accentTint },
  bannerText: { flexShrink: 1, color: palette.accentText },
  notice: { paddingHorizontal: 16, paddingVertical: 12, backgroundColor: palette.dangerTint, color: palette.danger, fontSize: 12 },
  note: { padding: 16, color: palette.text2, textAlign: 'center' },
  term: { flex: 1 },
  loading: { ...StyleSheet.absoluteFill, alignItems: 'center', justifyContent: 'center' },
  web: { flex: 1, backgroundColor: palette.code },
  bar: { flexDirection: 'row', alignItems: 'center', backgroundColor: palette.bar, paddingVertical: 6 },
  keysWrap: { flex: 1 },
  keys: { gap: 4, paddingHorizontal: 4, paddingRight: 32 },
  fade: { position: 'absolute', top: 0, bottom: 0, right: 0, width: 36, flexDirection: 'row' },
  fadeStep: { flex: 1, backgroundColor: palette.bar },
  key: {
    minWidth: 48,
    minHeight: minimumTarget(),
    paddingHorizontal: 10,
    justifyContent: 'center',
    alignItems: 'center',
    borderRadius: 6,
    backgroundColor: palette.surface2,
    marginLeft: 4,
  },
  keyOff: { opacity: 0.4 },
  mode: { minHeight: minimumTarget(), justifyContent: 'center', paddingHorizontal: 6, maxWidth: '34%' },
  compose: { flexDirection: 'row', alignItems: 'center', gap: 6, paddingHorizontal: 6, paddingTop: 6, backgroundColor: palette.bar },
  input: {
    flex: 1,
    minHeight: minimumTarget(),
    paddingHorizontal: 10,
    borderRadius: 6,
    backgroundColor: palette.surface,
    color: palette.text,
    fontFamily: MONO,
    fontSize: 15,
  },
  send: { minHeight: minimumTarget(), paddingHorizontal: 14, justifyContent: 'center', borderRadius: 6, backgroundColor: palette.accent },
  sendText: { color: palette.onAccent, fontWeight: '600' },
  keyText: { color: palette.text, fontSize: 15, fontFamily: MONO },
});
