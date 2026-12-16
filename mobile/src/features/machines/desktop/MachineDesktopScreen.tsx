import { localizedError } from "../../../i18n/localizedError";
import { useLocalizedState } from "../../../i18n/useLocalizedState";
import { useAppLanguage } from '../../../i18n/LanguageProvider';
import { translateApp } from '../../../i18n/appTranslation';
import { useEffect, useRef, useState } from 'react';
import { randomUUID } from 'expo-crypto';
import { Alert, AppState, Keyboard, KeyboardAvoidingView, Platform, StatusBar, StyleSheet, Text, TextInput, View } from 'react-native';
import { useIsFocused } from '@react-navigation/native';
import NetInfo from '@react-native-community/netinfo';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { WebView } from 'react-native-webview';
import { ActionButton, Field, Notice } from '../../../components/workspace/WorkspaceUI';
import { useTheme } from '../../../theme/ThemeContext';
import { createDesktopOrientation } from '../../../lib/desktopOrientation';
import { getAuthEpoch } from '../../../lib/auth/authEpoch';
import { subscribeAuthAccount } from '../../../lib/auth/authAccount';
import { loadStoredAuthSession } from '../../../lib/auth/sessionStore';
import { refreshAccessTokenIfNeeded, requestJson } from '../../../lib/api/http';
import { getApiBaseUrl } from '../../../lib/api/baseUrl';
import { canvasDocument } from './canvasDocument';
import { createCompositor } from './compositor';
import { desktopSocketUrl, type MachineDesktopParams } from './desktopRoutes';
import { createDesktopViewer, refusalLabel, type NoteOutcome, type TaskNote, type ViewerState, type ViewSocket } from './viewer';

export type { MachineDesktopParams } from './desktopRoutes';
export type MachineDesktopScreenProps = {
  route: { params: MachineDesktopParams };
  navigation: { goBack(): void };
  /** Host must protect native app-switcher snapshots before mounting. */
  privacyProtected?: boolean;
};
const documentSource = { html: canvasDocument(), baseUrl: 'about:blank' };
const NOTE_TIMEOUT_MS = 40_000;

function noteMessage(status: NoteOutcome | 'checking') {
  switch (status) {
    case 'checking': return translateApp('Checking task note delivery…');
    case 'applied': return translateApp('Task note applied. View it in the original chat.');
    case 'accepted': return translateApp('Task note accepted. View it in the original chat.');
    case 'unavailable': return translateApp('The original task can no longer receive this note.');
    case 'unconfirmed': return translateApp('Task note delivery could not be confirmed.');
    case 'conflict':
    case 'failed': return translateApp('The task note could not be sent.');
  }
}
const { lockDesktopLandscape, restorePortrait } = createDesktopOrientation(
  undefined,
  () => Platform.OS === 'ios' && Platform.isPad,
);

/** Root full-screen route. Control intent lives in the socket owner, never in
 * renderer messages. Native snapshot protection is required in addition to JS. */
export function MachineDesktopScreen({ route, navigation, privacyProtected = false }: MachineDesktopScreenProps) {
  const appLanguage = useAppLanguage().language;
  const focused = useIsFocused();
  const { colors } = useTheme();
  const insets = useSafeAreaInsets();
  const { nodeId, conversationId, contextId, display = 'secure', task } = route.params;
  const webView = useRef<WebView>(null);
  const privacyCover = useRef<View>(null);
  const [foreground, setForeground] = useState(AppState.currentState === 'active');
  const [oriented, setOriented] = useState(false);
  const [ready, setReady] = useState(false);
  const [retry, setRetry] = useState(0);
  const [hasPixels, setHasPixels] = useState(false);
  const [state, setState] = useState<ViewerState>({ phase: 'connecting', label: translateApp('Connecting to the desktop…') });
  const [overlay, setOverlay] = useState(true);
  const [keyboard, setKeyboard] = useState(false);
  const [draft, setDraft] = useState('');
  const [inputError, setInputError] = useLocalizedState<string>();
  const [noteSession, setNoteSession] = useState<string>();
  const [noteOpen, setNoteOpen] = useState(false);
  const [noteDraft, setNoteDraft] = useState('');
  const [noteStatus, setNoteStatus] = useState<NoteOutcome | 'checking'>();
  const noteRequest = useRef<TaskNote>(undefined);
  const viewerEpoch = useRef(getAuthEpoch());
  const rendererVersion = useRef(0);
  const version = rendererVersion.current;
  const rendererGeneration = useRef(0);
  const displayed = useRef(false);
  const viewer = useRef<ReturnType<typeof createDesktopViewer>>(undefined);
  const decodeTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const overlayTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const decoding = useRef<{ generation: number; sequence: string }>(undefined);
  const compositor = useRef<ReturnType<typeof createCompositor>>(undefined);
  const clear = () => {
    clearTimeout(decodeTimer.current); decoding.current = undefined;
    privacyCover.current?.setNativeProps({ style: { opacity: 1 } });
    displayed.current = false;
    setHasPixels(false); setKeyboard(false); setDraft(''); setInputError(undefined); Keyboard.dismiss();
    const generation = compositor.current?.reset() ?? 0;
    rendererGeneration.current = generation;
    webView.current?.injectJavaScript(`window.nyxDesktop?.clear(${generation});true;`);
  };
  const stop = () => { viewer.current?.stop(); viewer.current = undefined; clear(); };
  const close = () => { stop(); void restorePortrait().catch(() => {}); navigation.goBack(); };
  const revealOverlay = () => {
    setOverlay(true); clearTimeout(overlayTimer.current);
    overlayTimer.current = setTimeout(() => setOverlay(false), 4500);
  };
  useEffect(() => {
    if (noteStatus !== 'checking') return;
    const timeout = setTimeout(() => setNoteStatus('unconfirmed'), NOTE_TIMEOUT_MS);
    return () => clearTimeout(timeout);
  }, [noteStatus]);

  useEffect(() => {
    const subscription = AppState.addEventListener('change', next => {
      if (next !== 'active') {
        rendererVersion.current++;
        stop(); setReady(false); setOriented(false);
        setState({ phase: 'connecting', label: translateApp('Connecting to the desktop…') });
        void restorePortrait().catch(() => {});
      }
      setForeground(next === 'active');
    });
    return () => { subscription.remove(); stop(); clearTimeout(overlayTimer.current); void restorePortrait().catch(() => {}); };
  }, []);

  useEffect(() => {
    let current = true;
    if (!focused || !foreground) {
      stop(); setOriented(false); void restorePortrait().catch(() => {});
      return;
    }
    void lockDesktopLandscape().then(() => { if (current) setOriented(true); }).catch(error => {
      if (current) { stop(); setState({ phase: 'unavailable', label: refusalLabel(error) }); }
    });
    return () => { current = false; stop(); setOriented(false); void restorePortrait().catch(() => {}); };
  }, [focused, foreground, retry, version]);

  useEffect(() => {
    if (!privacyProtected || !focused || !foreground || !oriented || !ready || getAuthEpoch() !== viewerEpoch.current) { stop(); return; }
    const epoch = viewerEpoch.current;
    let mounted = true;
    const current = () => mounted && getAuthEpoch() === epoch && AppState.currentState === 'active' &&
      rendererVersion.current === version;
    compositor.current = createCompositor(frame => {
      if (!current()) return;
      decoding.current = { generation: frame.generation, sequence: frame.sequence };
      webView.current?.injectJavaScript(`window.nyxDesktop?.frame(${JSON.stringify(frame)});true;`);
      clearTimeout(decodeTimer.current);
      decodeTimer.current = setTimeout(() => {
        if (!current() || decoding.current?.generation !== frame.generation || decoding.current.sequence !== frame.sequence) return;
        if (displayed.current) viewer.current?.fail(translateApp('The desktop renderer stopped responding.'));
        else clear();
      }, 8000);
    }, () => viewer.current?.refresh());
    const activeViewer = createDesktopViewer({
      current, clear, state: value => {
        if (!current()) return;
        setState(value);
        webView.current?.injectJavaScript(`window.nyxDesktop?.control(${value.controls === true},${rendererGeneration.current});true;`);
        if (!value.controls) { setKeyboard(false); setDraft(''); setInputError(undefined); Keyboard.dismiss(); }
        revealOverlay();
      },
      noteSupport: sessionId => {
        if (current()) setNoteSession(sessionId);
      },
      noteResult: (requestId, outcome) => {
        if (current() && noteRequest.current?.request_id === requestId) setNoteStatus(outcome);
      },
      invalidated: () => {
        if (mounted && getAuthEpoch() !== epoch) {
          void restorePortrait().catch(() => {});
          navigation.goBack();
        }
      },
      frame: frame => compositor.current?.enqueue(frame),
      connect: async signal => {
        const guard = () => {
          if (signal.aborted || !current()) throw localizedError('Your sign-in session changed.');
        };
        await refreshAccessTokenIfNeeded();
        guard();
        await requestJson(`/assistant/nyxagent/machines/${encodeURIComponent(nodeId)}/contexts`, {
          invalidateSessionOnAuthFailure: false, signal, authorityGuard: guard,
        });
        const session = await loadStoredAuthSession();
        guard();
        if (!session?.accessToken) throw Object.assign(localizedError('Sign in to open this desktop.'), { statusCode: 401 });
        const NativeWebSocket = WebSocket as unknown as {
          new(url: string, protocols: string[], options: { headers: Record<string, string> }): ViewSocket;
        };
        return new NativeWebSocket(desktopSocketUrl(getApiBaseUrl(), { nodeId, conversationId, contextId, display }), [], { headers: { Authorization: `Bearer ${session.accessToken}` } });
      },
    });
    viewer.current = activeViewer; clear();
    const unsubscribe = NetInfo.addEventListener(network => {
      if (!current()) return;
      // A private or local NyxID API can be reachable when the public probe fails.
      activeViewer.setOnline(network.isConnected !== false);
      activeViewer.start();
    });
    return () => {
      mounted = false; unsubscribe(); activeViewer.stop();
      if (viewer.current === activeViewer) viewer.current = undefined;
      clear();
    };
  }, [privacyProtected, focused, foreground, oriented, ready, retry, nodeId, conversationId, contextId, display, appLanguage, version]);

  useEffect(() => subscribeAuthAccount(() => {
    rendererVersion.current++;
    stop();
    void restorePortrait().catch(() => {});
    navigation.goBack();
  }), [navigation]);

  const button = (label: string, action: () => void, disabled = false, longPress?: () => void) => <ActionButton
    key={label} label={label} variant="secondary" disabled={disabled}
    accessibilityHint={longPress ? translateApp("Touch and hold for task stop options") : undefined}
    onPress={() => { revealOverlay(); action(); }} onLongPress={longPress} />;
  const sendText = () => {
    if (!draft) return;
    if (viewer.current?.input({ tool: 'type_text', arguments: { text: draft } })) {
      setDraft(''); setInputError(undefined);
    } else {
      setInputError(() => (translateApp('Check control and try again in a moment, or send a shorter message.')));
    }
  };
  const controlOptions = () => {
    if (!state.controls) return;
    Alert.alert(translateApp('Desktop control'), translateApp('Stopping the task cancels its running machine work.'), [
      { text: translateApp('Cancel'), style: 'cancel' },
      { text: translateApp('Stop task'), style: 'destructive', onPress: () => viewer.current?.stopTask() },
    ]);
  };
  const canAddNote = !!task && task.desktopSessionId === noteSession && !!state.controls;
  const sendNote = () => {
    const text = noteDraft.trim();
    if (!task || !canAddNote || !text || noteRequest.current) return;
    const note = {
      request_id: randomUUID(),
      turn_id: task.turnId,
      desktop_session_id: task.desktopSessionId,
      text,
    };
    noteRequest.current = note;
    setNoteStatus(viewer.current?.handBackWithNote(note) ? 'checking' : 'unconfirmed');
    setNoteOpen(false);
    setNoteDraft('');
    Keyboard.dismiss();
  };
  const checkNote = () => {
    if (noteRequest.current && viewer.current?.checkNote(noteRequest.current))
      setNoteStatus('checking');
  };
  const handBack = () => {
    setNoteOpen(false);
    setNoteDraft('');
    viewer.current?.handBack();
  };
  const cancelNote = () => {
    setNoteOpen(false);
    setNoteDraft('');
    Keyboard.dismiss();
  };
  const unavailable = !privacyProtected || state.phase === 'unavailable';
  const visible = overlay || keyboard || noteOpen || unavailable || !hasPixels || state.taking;
  return <KeyboardAvoidingView style={styles.screen} behavior={Platform.OS === 'ios' ? 'padding' : undefined} onAccessibilityEscape={close}>
    <StatusBar hidden />
    {focused && foreground && <WebView key={version} ref={webView} source={documentSource} style={styles.webView}
      originWhitelist={['about:blank']} onShouldStartLoadWithRequest={request => request.url === 'about:blank'}
      javaScriptEnabled domStorageEnabled={false} cacheEnabled={false} incognito sharedCookiesEnabled={false}
      thirdPartyCookiesEnabled={false} allowFileAccess={false} allowFileAccessFromFileURLs={false}
      allowUniversalAccessFromFileURLs={false} javaScriptCanOpenWindowsAutomatically={false}
      setSupportMultipleWindows={false} allowsLinkPreview={false} allowsBackForwardNavigationGestures={false}
      scrollEnabled={false} bounces={false} textZoom={100} automaticallyAdjustContentInsets={false}
      onLoadStart={() => { if (rendererVersion.current === version) { stop(); setReady(false); } }}
      onContentProcessDidTerminate={() => {
        if (rendererVersion.current !== version) return;
        stop(); setReady(false); setState({ phase: 'unavailable', label: translateApp('The desktop renderer ended.') });
      }}
      onMessage={event => {
        if (rendererVersion.current !== version || !focused || AppState.currentState !== 'active' ||
            getAuthEpoch() !== viewerEpoch.current || event.nativeEvent.data.length > 20_000) return;
        try {
          const value = JSON.parse(event.nativeEvent.data) as Record<string, unknown>;
          if (value.type === 'ready') { setReady(true); return; }
          if (value.type === 'interaction') { revealOverlay(); return; }
          if (value.type === 'toggleOverlay') { setOverlay(previous => !previous); return; }
          if (value.type === 'input') {
            if (value.generation === rendererGeneration.current && displayed.current) viewer.current?.input(value.input);
            return;
          }
          if (value.type === 'unavailable') { stop(); setState({ phase: 'unavailable', label: translateApp('This device cannot render the desktop.') }); return; }
          if (value.type !== 'decoded' || typeof value.generation !== 'number' || typeof value.sequence !== 'string' || typeof value.ok !== 'boolean') return;
          if (decoding.current?.generation !== value.generation || decoding.current.sequence !== value.sequence) return;
          clearTimeout(decodeTimer.current); decoding.current = undefined;
          const accepted = compositor.current?.acknowledge({ generation: value.generation, sequence: value.sequence, ok: value.ok });
          if (accepted && viewer.current?.frameDrawn()) {
            displayed.current = true;
            privacyCover.current?.setNativeProps({ style: { opacity: 0 } }); setHasPixels(true);
          }
        } catch { viewer.current?.fail(translateApp('The desktop renderer returned unsupported data.')); }
      }} />}
    <View ref={privacyCover} pointerEvents="none" accessibilityElementsHidden importantForAccessibility="no-hide-descendants"
      style={[StyleSheet.absoluteFillObject, styles.cover, { opacity: hasPixels && focused && foreground ? 0 : 1 }]} />
    {visible && <View style={[styles.overlay, { top: Math.max(8, insets.top), left: Math.max(8, insets.left), right: Math.max(8, insets.right) }]}>
      {button(translateApp('Close'), close)}
      {button(state.controls ? translateApp('Hand back') : state.taking ? translateApp('Taking control…') : translateApp('Take control'), () => state.controls ? handBack() : viewer.current?.takeControl(), unavailable || !hasPixels || state.taking || noteStatus === 'checking', controlOptions)}
      {canAddNote && !noteOpen && button(translateApp('Add task note'), () => {
        setKeyboard(false);
        noteRequest.current = undefined;
        setNoteStatus(undefined);
        setNoteOpen(true);
      })}
      {button(translateApp('Keyboard'), () => setKeyboard(value => !value), !state.controls || noteOpen)}
      {button(translateApp('Refresh'), () => viewer.current?.refresh(), unavailable)}
    </View>}
    {(unavailable || !hasPixels || state.phase === 'attention') && <View pointerEvents="box-none" style={styles.messageWrap}>
      <Text accessibilityLiveRegion="polite" style={styles.message}>{privacyProtected ? state.label : translateApp('Desktop snapshot protection is unavailable on this device.')}</Text>
      {unavailable && <View style={styles.retryRow}>{button(translateApp('Retry'), () => { rendererVersion.current++; stop(); setReady(false); setState({ phase: 'connecting', label: translateApp('Connecting to the desktop…') }); setRetry(value => value + 1); })}{button(translateApp('Close desktop'), close)}</View>}
    </View>}
    {keyboard && !noteOpen && state.controls && <View style={[styles.keyboard, { backgroundColor: colors.card, bottom: Math.max(8, insets.bottom), left: Math.max(8, insets.left), right: Math.max(8, insets.right) }]}>
      {inputError && <Notice message={inputError} tone="error" />}
      <View style={styles.keyRow}>
        {(['ENTER', 'TAB', 'BACKSPACE', 'ESC'] as const).map(key => button(key === 'BACKSPACE' ? '⌫' : key, () => viewer.current?.input({ tool: 'press_key', arguments: { key } })))}
        {button(translateApp('Hide keyboard'), () => { setKeyboard(false); Keyboard.dismiss(); })}
      </View>
      <View style={styles.keyRow}><TextInput autoFocus value={draft} onChangeText={setDraft} maxLength={8192}
        accessibilityLabel={translateApp("Desktop text to send")} placeholder={translateApp("Type text, then Send")} placeholderTextColor="#a1a1aa" style={styles.textInput}
        autoCorrect={false} autoCapitalize="none" secureTextEntry onSubmitEditing={sendText} />{button(translateApp('Send'), sendText, !draft)}</View>
    </View>}
    {focused && foreground && (noteOpen || noteStatus) && (
      <View style={[styles.keyboard, {
        backgroundColor: colors.card, bottom: Math.max(8, insets.bottom),
        left: Math.max(8, insets.left), right: Math.max(8, insets.right),
      }]}>
        {noteStatus && (
          <>
            <Notice message={noteMessage(noteStatus)} tone={noteStatus === 'checking' ? 'info' : noteStatus === 'applied' || noteStatus === 'accepted' ? 'success' : 'error'} />
            <View style={styles.keyRow}>
              {noteStatus === 'unconfirmed' && noteSession === task?.desktopSessionId &&
                button(translateApp('Check note status'), checkNote, state.controls || state.taking)}
              {button(translateApp('Back to original chat'), close)}
            </View>
          </>
        )}
        {noteOpen && canAddNote && (
          <>
            <Field label={translateApp('Task note')} value={noteDraft} onChangeText={setNoteDraft}
              maxLength={240} autoCapitalize="sentences" returnKeyType="done" autoFocus />
            <View style={styles.keyRow}>
              {button(translateApp('Cancel'), cancelNote)}
              <ActionButton label={translateApp('Hand back and send note')} onPress={sendNote} disabled={!noteDraft.trim()} />
            </View>
          </>
        )}
        {noteOpen && !canAddNote && (
          <>
            <Notice message={translateApp('Desktop control ended before the note was sent.')} tone="error" />
            {button(translateApp('Back to original chat'), close)}
          </>
        )}
      </View>
    )}
    {!visible && <View style={styles.reveal}><ActionButton label="•••" accessibilityLabel={translateApp("Show desktop controls")} variant="secondary" onPress={revealOverlay} /></View>}
  </KeyboardAvoidingView>;
}
const styles = StyleSheet.create({
  screen: { flex: 1, backgroundColor: '#000' }, webView: { flex: 1, backgroundColor: '#000' },
  cover: { backgroundColor: '#000' }, overlay: { position: 'absolute', flexDirection: 'row', flexWrap: 'wrap', gap: 8 },
  messageWrap: { position: 'absolute', bottom: 24, left: 24, right: 24, alignItems: 'center' },
  message: { backgroundColor: '#18181be8', color: '#fafafa', padding: 12, borderRadius: 8, textAlign: 'center', fontSize: 15 },
  retryRow: { flexDirection: 'row', flexWrap: 'wrap', gap: 8, paddingTop: 12 },
  keyboard: { position: 'absolute', padding: 8, borderRadius: 12, gap: 8 }, keyRow: { flexDirection: 'row', gap: 8, flexWrap: 'wrap' },
  textInput: { flex: 1, minWidth: 120, color: '#fafafa', fontSize: 17, padding: 12, backgroundColor: '#27272a', borderRadius: 8 },
  reveal: { position: 'absolute', top: 8, left: 8, minWidth: 44 },
});
