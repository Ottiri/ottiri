import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { useKeyboardHeight } from '../ui/useKeyboardHeight';
import { minimumTarget } from '../ui/ThemedControls';
import { ThemedText as Text, ThemedTextInput as TextInput, ThemedButton as Button } from '../ui/ThemedControls';
import { useAppearance } from '../theme/AppearanceProvider';
import type { Palette } from '../theme/palette';
import * as Clipboard from 'expo-clipboard';
import { CameraView, useCameraPermissions } from 'expo-camera';
import * as Device from 'expo-device';
import { useRouter } from 'expo-router';
import { useRef, useState } from 'react';
import { ActivityIndicator, AppState, Keyboard, Linking, Platform, Pressable, ScrollView, StyleSheet, useWindowDimensions, View, type TextInput as NativeTextInput } from 'react-native';
import { useRing } from '../ring/context';
import { RingError } from '../ring/types';
import { useAppLock } from '../security/AppLockProvider';
import { strings } from '../strings';
import { debugLog, failureFields } from '../debugLog';

const PREFIX = 'osp1.';

/** The notice an unpaired phone shows above Pair again. */
function noticeText(reason: 'removed' | 'join-not-done'): string {
  // The phone's own interrupted join did not happen: the "not committed" text.
  return reason === 'join-not-done' ? strings.pairErrors.not_committed : strings.pair.removedNotice;
}

/** The message for a failed pairing. */
export function pairErrorMessage(e: unknown): string {
  if (e instanceof RingError) {
    const f = e.failure;
    switch (f.kind) {
      case 'invalid-offer':
        return strings.pairErrors.invalid;
      case 'pairing':
        if (strings.pairErrors[f.code]) return strings.pairErrors[f.code];
        break;
      case 'already-paired':
        return strings.pairErrors.already_paired;
      case 'keys-unavailable':
        return strings.pairErrors.keys_unavailable;
      case 'network':
        return strings.pairErrors.relay;
      default:
        break;
    }
  }
  // Unmapped: the generic text, and its kind and code to the debug log (never words).
  debugLog('pair-unmapped', failureFields(e));
  return strings.pairErrors.generic;
}

/**
 * iOS asks the person before an app reads the clipboard by itself, and a refusal looks like an empty
 * clipboard. The system's own Paste button needs no question; it is grey while there is no text to paste.
 */
function PasteButton({ onText }: { onText: (text: string) => void }) {
  const { palette } = useAppearance();
  const { fontScale } = useWindowDimensions();
  const [empty, setEmpty] = useState(false);
  const styles = stylesFor(palette);
  if (Clipboard.isPasteButtonAvailable) {
    const scale = Math.max(1, fontScale);
    return (
      <Clipboard.ClipboardPasteButton
        testID="pair-paste"
        acceptedContentTypes={['plain-text']}
        displayMode="labelOnly"
        cornerStyle="medium"
        backgroundColor={palette.surface2}
        foregroundColor={palette.text}
        style={{ width: 88 * scale, height: minimumTarget() * scale }}
        onPress={data => { if (data.type === 'text' && data.text.trim()) onText(data.text.trim()); }}
      />
    );
  }
  return (
    <>
      {empty && <Text testID="pair-paste-empty" accessibilityLiveRegion="polite" style={styles.pasteEmpty}>{strings.pair.pasteEmpty}</Text>}
      <Button
        testID="pair-paste"
        title={strings.pair.pasteButton}
        accessibilityLabel={strings.pair.pasteA11y}
        variant="secondary"
        onPress={async () => {
          const pasted = (await Clipboard.getStringAsync().catch(() => '')).trim();
          setEmpty(!pasted);
          if (pasted) onText(pasted);
        }}
      />
    </>
  );
}

function Scanner({ onCode }: { onCode: (text: string) => void }) {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const [permission, request] = useCameraPermissions();
  if (!permission) {
    return <ActivityIndicator />;
  }
  if (!permission.granted) {
    return (
      <View style={styles.block}>
        <Text>{permission.canAskAgain ? strings.pair.cameraNeeded : strings.pair.cameraDenied}</Text>
        {permission.canAskAgain ? <Button title={strings.pair.cameraAllow} onPress={request} /> : <Button title="Open camera settings" onPress={() => void Linking.openSettings()} />}
      </View>
    );
  }
  return (
    <CameraView
      testID="pair-camera"
      style={styles.camera}
      barcodeScannerSettings={{ barcodeTypes: ['qr'] }}
      onBarcodeScanned={({ data }) => {
        // Only Ottiri pairing codes; any other QR code is ignored.
        if (typeof data === 'string' && data.trim().startsWith(PREFIX)) {
          onCode(data.trim());
        }
      }}
    />
  );
}

type Phase =
  | { kind: 'input' }
  | { kind: 'pairing' }
  | { kind: 'failed'; message: string };

/**
 * Pair this phone: a scanned or pasted pairing code (`osp1.`) pairs at once, with the name
 * typed here (no preview, no second confirmation). After a verified removal the notice shows
 * first; while this phone's own interrupted join is finishing, no new
 * pairing starts.
 */
export default function Pair() {
  const { palette } = useAppearance();
  const styles = stylesFor(palette);
  const insets = useSafeAreaInsets();
  const bottom = { paddingBottom: 16 + insets.bottom };
  const keyboard = useKeyboardHeight({ trackIOSFrameChanges: true });
  // Older Android already resizes the window; iOS and edge-to-edge Android overlay it.
  const keyboardInset = Platform.OS === 'android' && Number(Platform.Version) < 35 ? 0 : keyboard;
  const form = useRef<ScrollView>(null);
  const offerInput = useRef<NativeTextInput>(null);
  const offerTop = useRef(0);
  const { client, status, refresh } = useRing();
  const router = useRouter();
  const { isLocked } = useAppLock();
  const [tab, setTab] = useState<'scan' | 'paste'>('scan');
  const [text, setText] = useState('');
  const [name, setName] = useState(Device.modelName ?? strings.pair.defaultName);
  const [phase, setPhase] = useState<Phase>({ kind: 'input' });
  const [noticeSeen, setNoticeSeen] = useState(false);
  const seen = useRef<string | null>(null);
  const joining = status.kind === 'unpaired' && !!status.joining;
  const notice = status.kind === 'unpaired' && !noticeSeen ? status.notice : undefined;

  const pair = async (offer: string) => {
    setPhase({ kind: 'pairing' });
    try {
      await client.pair(offer, name.trim() || (Device.modelName ?? strings.pair.defaultName));
    } catch (e) {
      setPhase({ kind: 'failed', message: pairErrorMessage(e) });
      // Lost keys route to recovery (StatusRouter).
      refresh();
      return;
    }
    // The phone is paired: a failure to show it is not a failed pairing.
    try {
      refresh();
      router.replace('/inbox');
    } catch { /* the next status refresh shows it */ }
  };

  const useCode = (raw: string) => {
    const offer = raw.trim();
    if (phase.kind !== 'input' || joining || seen.current !== null) {
      return;
    }
    try {
      if (isLocked() || AppState.currentState !== 'active') {
        // Nobody sees this screen: nothing pairs.
        throw new RingError({ kind: 'stale', reason: 'not-in-front' });
      }
      // Checked first, so an invalid or expired code shows its error without a pairing.
      const preview = client.parseOffer(offer);
      seen.current = offer;
      if (preview.expiresAt <= Math.floor(Date.now() / 1000)) {
        setPhase({ kind: 'failed', message: strings.pairErrors.expired });
        return;
      }
    } catch (e) {
      setPhase({ kind: 'failed', message: pairErrorMessage(e) });
      return;
    }
    void pair(offer);
  };

  const reset = () => {
    seen.current = null;
    setText('');
    setPhase({ kind: 'input' });
  };

  if (joining) {
    return (
      <ScrollView contentContainerStyle={[styles.root, bottom]} keyboardShouldPersistTaps="handled">
        <ActivityIndicator />
        <Text testID="pair-joining" style={styles.center}>{strings.pair.finishingJoin}</Text>
        <Button title={strings.pair.finishingTryAgain} testID="pair-joining-try-again" variant="secondary" onPress={() => client.checkPending()} />
      </ScrollView>
    );
  }

  if (phase.kind === 'pairing') {
    return (
      <ScrollView contentContainerStyle={[styles.root, bottom]} keyboardShouldPersistTaps="handled">
        <ActivityIndicator />
        <Text testID="pair-pairing" style={styles.center}>{strings.pair.pairing}</Text>
        <Button title={strings.pair.cancel} testID="pair-cancel" onPress={() => client.cancelPairing()} />
      </ScrollView>
    );
  }

  if (phase.kind === 'failed') {
    return (
      <ScrollView contentContainerStyle={[styles.root, bottom]} keyboardShouldPersistTaps="handled">
        <Text testID="pair-error" style={styles.error}>
          {phase.message}
        </Text>
        <Button title={strings.pair.tryAgain} testID="pair-try-again" onPress={reset} />
      </ScrollView>
    );
  }

  if (notice) {
    return (
      <ScrollView contentContainerStyle={[styles.root, bottom]} keyboardShouldPersistTaps="handled">
        <Text testID="pair-notice">{noticeText(notice.reason)}</Text>
        <Button title={strings.pair.pairAgain} testID="pair-again" onPress={() => { setTab('scan'); setNoticeSeen(true); }} />
      </ScrollView>
    );
  }

  return (
    <View testID="pair-input-screen" style={[styles.screen, {
      paddingLeft: insets.left, paddingRight: insets.right, paddingBottom: Math.max(insets.bottom, keyboardInset),
    }]}>
      <ScrollView
        ref={form}
        testID="pair-form"
        style={styles.screen}
        contentContainerStyle={styles.root}
        keyboardShouldPersistTaps="handled"
        onLayout={() => {
          // When the keyboard shortens the form, keep the focused offer editor in view.
          if (offerInput.current?.isFocused()) {
            form.current?.scrollTo({ y: offerTop.current, animated: false });
          }
        }}
      >
        {/* The screen title is the native header's (no second in-page title). */}
        <Text testID="pair-intro">{strings.pair.intro}</Text>
        <View style={styles.block}>
          <Text>{strings.pair.nameLabel}</Text>
          <TextInput testID="pair-name" accessibilityLabel={strings.pair.nameLabel} style={styles.input} value={name} onChangeText={setName} maxLength={64} />
        </View>
        <View style={styles.tabs}>
          {(['scan', 'paste'] as const).map(mode => <Pressable key={mode} accessibilityRole="tab" accessibilityState={{ selected: tab === mode }}
            testID={`pair-tab-${mode}`}
            onPress={() => setTab(mode)} style={[styles.tab, { backgroundColor: tab === mode ? palette.accentTint : palette.surface }]}>
            <Text style={{ color: tab === mode ? palette.accentText : palette.text2, fontWeight: '600', textAlign: 'center' }}>{mode === 'scan' ? strings.pair.scanTab : strings.pair.pasteTab}</Text>
          </Pressable>)}
        </View>
        {tab === 'scan' ? (
          <Scanner onCode={useCode} />
        ) : (
          <View style={styles.block} onLayout={e => { offerTop.current = e.nativeEvent.layout.y; }}>
            <TextInput
              ref={offerInput}
              testID="pair-text"
              style={[styles.input, styles.offerInput]}
              accessibilityLabel={strings.pair.textLabel}
              secureTextEntry={false}
              value={text}
              onChangeText={setText}
              placeholder={strings.pair.pastePlaceholder}
              autoCapitalize="none"
              autoCorrect={false}
              multiline
              scrollEnabled
            />
            <View style={styles.pasteRow}>
              <PasteButton onText={setText} />
            </View>
          </View>
        )}
      </ScrollView>
      {tab === 'paste' && (
        <View style={styles.footer}>
          <Button testID="pair-continue" title={strings.pair.useCode} disabled={!text.trim()} onPress={() => {
            Keyboard.dismiss();
            useCode(text);
          }} />
        </View>
      )}
    </View>
  );
}

const stylesFor = (palette: Palette) => StyleSheet.create({
  screen: { flex: 1 },
  root: { flexGrow: 1, padding: 20, gap: 16 },
  block: { gap: 8 },
  pasteRow: { flexDirection: 'row', justifyContent: 'flex-end', alignItems: 'center', gap: 12 },
  pasteEmpty: { flex: 1, color: palette.text2 },
  tabs: { flexDirection: 'row', gap: 8 },
  tab: { flex: 1, minHeight: 48, paddingVertical: 8, paddingHorizontal: 4, borderRadius: 10, justifyContent: 'center', alignItems: 'center' },
  footer: { paddingHorizontal: 20, paddingTop: 4, paddingBottom: 16 },
  camera: { flex: 1, minHeight: 280 },
  input: { borderWidth: 1, borderColor: palette.text2, borderRadius: 6, padding: 8, minHeight: minimumTarget() },
  offerInput: { maxHeight: 112, textAlignVertical: 'top' },
  center: { textAlign: 'center' },
  error: { color: palette.danger, fontSize: 16 },
});
