// The WebView in tests: a View that records what is injected into the page and keeps its
// props, so a test can play the page (`webview.message({ t: 'ready' })`).
import { forwardRef, useImperativeHandle } from 'react';
import { View } from 'react-native';

type Props = Record<string, unknown> & { testID?: string };

export const webview = {
  /** Every injectJavaScript call, in order. */
  injected: [] as string[],
  /** The props of the WebView rendered last. */
  props: null as Props | null,
  mounted: 0,
  reset() {
    this.injected = [];
    this.props = null;
    this.mounted = 0;
  },
  /** The page posts `msg` (an object, or a raw string). */
  message(msg: unknown) {
    const data = typeof msg === 'string' ? msg : JSON.stringify(msg);
    (this.props?.onMessage as ((e: unknown) => void) | undefined)?.({ nativeEvent: { data } });
  },
};

export const WebView = forwardRef<{ injectJavaScript(s: string): void }, Props>(function WebView(props, ref) {
  webview.props = props;
  useImperativeHandle(ref, () => ({
    injectJavaScript(s: string) {
      webview.injected.push(s);
    },
  }));
  return <View testID={typeof props.testID === 'string' ? props.testID : 'webview'} />;
});

export default WebView;
