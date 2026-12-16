import { localizedError } from "../../../i18n/localizedError";
import { useLocalizedState } from "../../../i18n/useLocalizedState";
import { translateApp } from "../../../i18n/appTranslation";
import { VoiceRippleBanner } from "../../../components/avatar/VoiceRippleBanner";
import { useAgentAvatarsEnabled } from "../../../lib/avatars/agentAvatarsFlag";
import { AgentAvatar } from "../../../components/AgentAvatar";
import type { AgentIdentity } from "../../../components/agentAvatarModel";
import {
  resolveAvatar,
  resolveProcess,
} from "../../../lib/avatars/agentAvatars";
import {
  useEffect,
  useRef,
  useState,
  type ComponentProps,
  type ReactNode,
} from "react";
import { useAppLanguage } from "../../../i18n/LanguageProvider";
import {
  ActivityIndicator,
  AppState,
  Pressable,
  ScrollView,
  StyleSheet,
  Text,
  View,
} from "react-native";
import { useIsFocused } from "@react-navigation/native";
import { useQuery } from "@tanstack/react-query";
import * as WebBrowser from "expo-web-browser";
import {
  AudioLines,
  ChevronsUpDown,
  Ellipsis,
  Hand,
  Mic,
  MicOff,
  PhoneOff,
  X,
} from "lucide-react-native";
import {
  ActionButton,
  Card,
  Label,
  Notice,
} from "../../../components/workspace/WorkspaceUI";
import { SettingsRow } from "../../../components/settings/SettingsList";
import { WorkspaceSelectionSheet } from "../../../components/workspace/WorkspaceSelectionField";
import { useReducedMotion } from "../../../lib/accessibility/useReducedMotion";
import { nativeVoiceEnvironment } from "../../../lib/api/assistantVoiceApi";
import { useNetworkStatus } from "../../../hooks/useNetworkStatus";
import { useTheme } from "../../../theme/ThemeContext";
import { fonts } from "../../../theme/designTokens";
import { ChatComposerFrame } from "../ChatComposer";
import { DictationWaveform } from "../DictationWaveform";
import { useNativeVoice } from "./useNativeVoice";
import { useVoiceLevels } from "./useVoiceLevels";
import { VoiceComposerAura } from "./VoiceComposerAura";
import { VoiceMediaBridge } from "./VoiceMediaBridge";
import type { VoiceAuraPhase } from "./voiceAuraState";
import { withVoiceRequestDeadline } from "./voiceRequestDeadline";
import {
  chooseVoiceOption,
  resolveVoicePreferences,
  voiceElapsed,
  voiceOptionKey,
  voiceTariff,
} from "./voiceSelection";
import type {
  VoiceOption,
  VoicePreferences,
  VoiceSnapshot,
} from "./voiceContracts";
import { useRailScrollIndicator } from "../../../components/workspace/workspaceFloatingInset";

type Props = {
  thread: string;
  agentName: string;
  agent?: AgentIdentity;
  onClose: () => void;
  onUpdate: () => void;
  /** Scrolls the main chat to the approval; it does not stop the call or task. */
  onReview?: (acknowledgementId?: string) => void;
  /** The main chat is the only transcript surface. */
  onSnapshot?: (snapshot: VoiceSnapshot | undefined) => void;
  /** Controlled by the main chat's top-right Voice preferences action. */
  preferencesOpen?: boolean;
  onPreferencesClose?: () => void;
};
type Task = VoiceSnapshot["tasks"][number];
type CallSelection = { option: VoiceOption; preferences: VoicePreferences };

const TASK_STATE: Record<Task["state"], string> = {
  get queued() {
    return translateApp("Queued");
  },
  get claimed() {
    return translateApp("Running");
  },
  get awaiting_confirmation() {
    return translateApp("Needs your OK");
  },
  get completed() {
    return translateApp("Done");
  },
  get cancelled() {
    return translateApp("Ended");
  },
};

function taskState(task: Task) {
  if (task.state !== "cancelled") return TASK_STATE[task.state];
  if (task.outcome === "failed") return translateApp("Failed");
  if (task.outcome === "cancelled") return translateApp("Stopped");
  return TASK_STATE.cancelled;
}

async function loadVoiceSelection<T>(
  signal: AbortSignal,
  operation: (signal: AbortSignal) => Promise<T>,
) {
  const controller = new AbortController();
  const cancel = () => controller.abort(signal.reason);
  if (signal.aborted) cancel();
  else signal.addEventListener("abort", cancel, { once: true });
  try {
    return await withVoiceRequestDeadline(controller, () =>
      operation(controller.signal),
    );
  } catch (cause) {
    if (
      cause &&
      typeof cause === "object" &&
      "name" in cause &&
      cause.name === "VoiceRequestTimeoutError"
    )
      throw localizedError("Voice options could not load.");
    throw cause;
  } finally {
    signal.removeEventListener("abort", cancel);
  }
}

/** Voice replaces the text composer; the main chat keeps all words and cards. */
export function AssistantVoiceConversation(props: Props) {
  useAppLanguage();
  const [setup] = useState(() => {
    try {
      return { environment: nativeVoiceEnvironment() };
    } catch {
      return {
        error: translateApp(
          "Voice needs the configured NyxID frontend and API addresses. You can continue chatting with text.",
        ),
      };
    }
  });
  return setup.environment ? (
    <VoiceConversation
      key={`${props.thread}:${setup.environment.epoch}`}
      {...props}
      environment={setup.environment}
    />
  ) : (
    <ChatComposerFrame style={styles.frame} bounce={false}>
      <Notice message={setup.error ?? translateApp("Voice is unavailable.")} tone="error" />
      <ActionButton
        label={translateApp("Return to chat")}
        variant="secondary"
        onPress={props.onClose}
      />
    </ChatComposerFrame>
  );
}

function VoiceConversation({
  thread,
  agentName,
  agent,
  onClose,
  onUpdate,
  onReview,
  onSnapshot,
  preferencesOpen,
  onPreferencesClose,
  environment,
}: Props & {
  environment: ReturnType<typeof nativeVoiceEnvironment>;
}) {
  const railIndicator = useRailScrollIndicator();
  const appLanguage = useAppLanguage().language;
  const { colors } = useTheme();
  const { t } = useAppLanguage();
  const reducedMotion = useReducedMotion();
  const avatarsEnabled = useAgentAvatarsEnabled();
  const focused = useIsFocused();
  const { isConnected } = useNetworkStatus();
  const voice = useNativeVoice(thread, environment, onUpdate);
  const levels = useVoiceLevels(voice.media);
  const [tasksOpen, setTasksOpen] = useState(false);
  const [taskDetailsId, setTaskDetailsId] = useState<string>();
  const [localPreferencesOpen, setLocalPreferencesOpen] = useState(false);
  const [pricingOpen, setPricingOpen] = useState(false);
  const [now, setNow] = useState(Date.now());
  const [voicePickerScope, setVoicePickerScope] = useState<string>();
  const voicePickerContent = useRef<{
    options: { value: string; label: string }[];
    value: string[];
  }>({ options: [], value: [] });
  const [showErrorDetails, setShowErrorDetails] = useState(false);
  const [billingOpenError, setBillingOpenError] = useState(false);
  const [preferencesError, setPreferencesError] = useState(false);
  const [savingPreferences, setSavingPreferences] = useState(false);
  const [modeChoice, setModeChoice] =
    useState<VoicePreferences["input_mode"]>();
  const [voiceChoice, setVoiceChoice] = useState<string>();
  const [callSelection, setCallSelection] = useState<CallSelection>();
  const [endRequested, setEndRequested] = useState(false);
  const [endingLocal, setEndingLocal] = useState(false);
  const [checkingLocal, setCheckingLocal] = useState(false);
  type Restart = {
    scope: string;
    sessionId: string;
    thread: string;
    phase: "disconnecting" | "starting";
  };
  const [restart, setRestart] = useState<Restart>();
  const restartIntent = useRef<Restart | undefined>(undefined);
  const restartConsidered = useRef(false);
  const [restartExpired, setRestartExpired] = useState(false);
  const [restartNotice, setRestartNotice] = useLocalizedState<string>();
  const entry = useRef({ thread, epoch: environment.epoch, attempted: false });
  const closed = useRef(false);
  const mounted = useRef(true);
  const endBusy = useRef(false);
  const checkBusy = useRef(false);
  const saveBusy = useRef(false);
  const callbacks = useRef({ onSnapshot });
  callbacks.current = { onSnapshot };
  if (
    entry.current.thread !== thread ||
    entry.current.epoch !== environment.epoch
  ) {
    entry.current = { thread, epoch: environment.epoch, attempted: false };
  }
  const options = useQuery({
    queryKey: ["workspace", "voice-options", environment.epoch, thread],
    queryFn: ({ signal }) =>
      loadVoiceSelection(signal, (requestSignal) =>
        environment.api.options(thread, requestSignal),
      ),
    enabled: focused && isConnected,
    retry: false,
  });
  const settings = useQuery({
    queryKey: ["workspace", "voice-settings", environment.epoch],
    queryFn: ({ signal }) =>
      loadVoiceSelection(signal, (requestSignal) =>
        environment.api.settings(requestSignal),
      ),
    enabled: focused && isConnected,
    retry: false,
  });
  const saved = settings.data?.voice;
  const choices = options.data?.options ?? [];
  const selectionReady = options.isSuccess && settings.isSuccess;
  const cachedOption =
    options.data && settings.data
      ? chooseVoiceOption(choices, saved)
      : undefined;
  const option = selectionReady ? cachedOption : undefined;
  const isGrok = option?.voice.protocol === "xai_realtime";
  const nextPreferences = option
    ? resolveVoicePreferences(option, saved, {
        input_mode: modeChoice,
        voice: voiceChoice,
      })
    : undefined;
  const nextMode = nextPreferences?.input_mode ?? "automatic";
  const nextVoice = nextPreferences?.voice ?? null;
  const missingVoice =
    !!option &&
    !!nextVoice &&
    !option.voice.voices.some((row) => row.id === nextVoice);
  // A live call keeps its source and voice; the inline selector changes only
  // the current call's listening mode.
  const inputMode = callSelection?.preferences.input_mode ?? nextMode;
  const currentOption = callSelection?.option ?? option;
  const currentVoice = callSelection?.preferences.voice ?? nextVoice;
  const voiceLabel = currentOption?.voice.voices.find(
    (row) => row.id === currentVoice,
  )?.label;
  const session = voice.snapshot?.session;
  const sessionTerminal =
    session?.state === "closed" || session?.state === "failed";
  const userEndedCall =
    session?.state === "closed" && session.end_reason === "user_ended";
  const conflictTerminal =
    voice.conflict?.state === "closed" || voice.conflict?.state === "failed";
  // A terminal session may retain end_requested; it has already finished.
  // Its final snapshot also supersedes the same call's pending cleanup metadata.
  const conflict =
    voice.conflict &&
    !conflictTerminal &&
    !(sessionTerminal && voice.conflict.id === session?.id)
      ? voice.conflict
      : null;
  const confirmedEnd =
    voice.confirmedEnded &&
    !voice.starting &&
    !voice.connected &&
    !conflict &&
    !voice.conflictUnknown;
  const terminal =
    sessionTerminal || (!session && conflictTerminal) || confirmedEnd;
  const active = voice.starting || voice.connected;
  const uncertain = voice.conflictUnknown;
  const confirmingEnd =
    (endRequested && !terminal) ||
    !!conflict?.end_requested ||
    conflict?.state === "closing" ||
    (!terminal && (session?.state === "closing" || !!session?.end_requested));
  const checking = checkingLocal || voice.checkingConflict;
  const ending = endingLocal || voice.endingConflict;
  const muted = session?.muted ?? false;
  const microphoneBlocked =
    muted ||
    !!session?.input_muted ||
    confirmingEnd ||
    session?.state !== "active";
  // This flag comes from the client's actual setInput decision, not captions.
  const listening =
    !!voice.inputEnabled &&
    focused &&
    isConnected &&
    voice.connected &&
    !microphoneBlocked &&
    !conflict &&
    !uncertain;
  const outputActive =
    voice.connected && levels.speaking && !voice.speakerMuted && !confirmingEnd;
  const avatarProcess = resolveProcess({
    surface: "voice",
    voice: { inputAccepting: listening, outputPlaying: outputActive },
    connection: voice.reconnecting
      ? { status: "reconnecting" }
      : voice.starting
        ? { status: "connecting" }
        : voice.connected
          ? { status: "ready" }
          : undefined,
  });
  const avatarMood =
    avatarProcess.state === "idle" && avatarProcess.connection
      ? avatarProcess.connection
      : avatarProcess.state;
  const tasks = voice.snapshot?.tasks ?? [];
  const needsOk = tasks.some((task) => task.state === "awaiting_confirmation");
  const pendingTasks = tasks.filter(
    (task) => task.state === "queued" || task.state === "claimed",
  ).length;
  const running = pendingTasks > 0;
  const failedTasks = tasks.filter(
    (task) => task.state === "cancelled" && task.outcome === "failed",
  ).length;
  const taskActivity = needsOk
    ? translateApp("Needs your OK")
    : pendingTasks
      ? (pendingTasks === 1 ? translateApp("{{pendingTasks}} task in progress", { pendingTasks: pendingTasks }) : translateApp("{{pendingTasks}} tasks in progress", { pendingTasks: pendingTasks }))
      : failedTasks
        ? translateApp(
            failedTasks === 1 ? "{{count}} task failed"
              : "{{count}} tasks failed",
            { count: failedTasks },
          )
        : translateApp("Task activity");
  const hasCall =
    active ||
    (!!session && !terminal) ||
    !!conflict ||
    uncertain ||
    confirmingEnd;
  const canStart =
    !!option?.available &&
    !missingVoice &&
    !hasCall &&
    !conflict &&
    !uncertain &&
    !checking &&
    !ending &&
    !confirmingEnd &&
    isConnected &&
    focused &&
    selectionReady;
  const canChangePreferences =
    selectionReady && !!option?.available && isConnected && !savingPreferences;
  const preferencesVisible = preferencesOpen ?? localPreferencesOpen;
  const selectionScope = JSON.stringify([
    environment.epoch,
    thread,
    cachedOption ? voiceOptionKey(cachedOption) : null,
  ]);
  const restartScope = JSON.stringify([selectionScope, nextVoice, nextMode]);
  const restarting = restart?.scope === restartScope;
  const canReplaceCall =
    !!conflict &&
    !uncertain &&
    !checking &&
    !ending &&
    canChangePreferences &&
    !missingVoice &&
    focused;
  const restartContext = useRef({
    scope: restartScope,
    allowed: canReplaceCall,
  });
  restartContext.current = { scope: restartScope, allowed: canReplaceCall };
  const pickerContext = useRef({ scope: selectionScope, allowed: false });
  pickerContext.current = {
    scope: selectionScope,
    allowed:
      preferencesVisible &&
      focused &&
      canChangePreferences &&
      voicePickerScope === selectionScope,
  };
  const status = restarting
    ? restart.phase === "starting"
      ? translateApp("Starting new call…")
      : translateApp("Disconnecting previous call…")
    : checking
      ? translateApp("Checking call status…")
      : ending
        ? translateApp("Ending…")
        : confirmingEnd
          ? translateApp("Finishing call…")
          : uncertain
            ? translateApp("Call status unconfirmed")
            : conflict
              ? translateApp("Call already active")
              : voice.reconnecting
                ? translateApp("Reconnecting")
                : !isConnected
                ? translateApp("Offline")
                : voice.starting
                  ? translateApp("Connecting…")
                  : voice.connected
                    ? outputActive
                      ? translateApp("Assistant is speaking")
                      : muted
                        ? translateApp("Microphone off")
                        : listening
                          ? translateApp("Listening")
                          : inputMode === "push_to_talk" && !microphoneBlocked
                            ? translateApp("Ready")
                            : translateApp("Microphone paused")
                    : voice.error || voice.recovery
                      ? translateApp("Unable to start")
                      : terminal
                        ? translateApp("Call ended")
                        : missingVoice
                          ? translateApp("Choose a voice")
                          : options.error ||
                              settings.error ||
                              (selectionReady && !option?.available)
                            ? translateApp("Voice unavailable")
                            : selectionReady
                              ? translateApp("Connecting…")
                              : translateApp("Preparing voice…");
  // "–" until the provider is ready, then the call clock from 00:00.
  const duration =
    voice.starting || voice.connectedAt === undefined
      ? "-"
      : voiceElapsed(
          new Date(voice.connectedAt).toISOString(),
          null,
          voice.disconnectedAt ?? now,
        ).padStart(5, "0");
  const needsRetry =
    (entry.current.attempted ||
      !!voice.error ||
      !!voice.recovery ||
      !!voice.snapshot) &&
    !hasCall;

  useEffect(() => {
    mounted.current = true;
    closed.current = false;
    return () => {
      mounted.current = false;
      callbacks.current.onSnapshot?.(undefined);
    };
  }, [thread, environment]);
  useEffect(() => {
    callbacks.current.onSnapshot?.(voice.snapshot ?? undefined);
  }, [voice.snapshot]);
  useEffect(() => {
    if (!active && !confirmingEnd) return;
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active, confirmingEnd]);
  useEffect(() => {
    setShowErrorDetails(false);
  }, [voice.error]);
  useEffect(() => {
    // A mounted live call also keeps its original source and voice while the
    // user edits next-call preferences or the settings query refreshes.
    if (active && !callSelection && option) {
      const chosen = preferences(nextMode);
      if (chosen) setCallSelection({ option, preferences: chosen });
    }
  }, [active, callSelection, option, nextMode]);
  useEffect(() => {
    // Entering voice may wait for this chat's already requested End. An active
    // call, unknown slot, or previous failed attempt requires an explicit action.
    if (!restartConsidered.current && conflict) {
      if (
        !conflict.end_requested ||
        voice.conflictThread !== thread ||
        voice.snapshot ||
        voice.error ||
        voice.recovery ||
        endRequested
      ) {
        restartConsidered.current = true;
      } else if (focused && isConnected && selectionReady) {
        restartConsidered.current = true;
        queueRestart(conflict.id, thread);
      }
    }
  }, [conflict, voice.conflictThread, selectionReady, focused, isConnected]);
  useEffect(() => {
    const intent = restartIntent.current;
    if (!intent) return;
    const replaced =
      conflict &&
      (conflict.id !== intent.sessionId ||
        voice.conflictThread !== intent.thread);
    const endedForAnotherReason =
      sessionTerminal &&
      session?.id === intent.sessionId &&
      session.end_reason !== "user_ended";
    if (
      !focused ||
      !isConnected ||
      intent.scope !== restartScope ||
      endRequested ||
      uncertain ||
      voice.error ||
      voice.recovery ||
      replaced ||
      endedForAnotherReason
    ) {
      if (endedForAnotherReason)
        setRestartNotice(
          () => (translateApp("The previous call ended. Start a new call when ready.")),
        );
      cancelRestart();
      return;
    }
    if (intent.phase === "starting") {
      if (voice.connected) cancelRestart();
      return;
    }
    if (confirmedEnd && canStart && !closed.current) {
      const starting = { ...intent, phase: "starting" as const };
      restartIntent.current = starting;
      setRestart(starting);
      void start().then((accepted) => {
        if (accepted === false && restartIntent.current === starting) {
          cancelRestart();
          setRestartNotice(
            () => (translateApp("The new call did not start. Try again when ready.")),
          );
        }
      });
    }
  }, [
    restart,
    restartScope,
    focused,
    isConnected,
    endRequested,
    uncertain,
    voice.error,
    voice.recovery,
    conflict,
    voice.conflictThread,
    session,
    confirmedEnd,
    canStart,
    voice.connected,
    voice.starting,
    appLanguage,
  ]);
  useEffect(() => {
    if (!restart || restart.phase !== "disconnecting") return;
    // The ordinary six-check budget may finish before the provider closes.
    // An explicit restart owns additional read-only checks only until this deadline.
    const interval = setInterval(() => {
      if (
        restartIntent.current === restart &&
        AppState.currentState === "active" &&
        !endBusy.current
      )
        void voice.checkConflict(false);
    }, 500);
    const timer = setTimeout(() => {
      if (restartIntent.current !== restart) return;
      cancelRestart();
      setRestartExpired(true);
    }, 30_000);
    return () => {
      clearTimeout(timer);
      clearInterval(interval);
    };
  }, [restart]);
  useEffect(() => {
    const subscription = AppState.addEventListener("change", (state) => {
      if (state === "background") cancelRestart();
    });
    return () => {
      subscription.remove();
      restartIntent.current = undefined;
    };
  }, []);
  useEffect(() => {
    // One explicit entry owns one automatic attempt. A conflict, failed start
    // or existing call must never silently turn into a replacement call.
    if (
      active ||
      voice.snapshot ||
      voice.conflict ||
      uncertain ||
      voice.error ||
      voice.recovery
    )
      entry.current.attempted = true;
    if (!entry.current.attempted && canStart) {
      entry.current.attempted = true;
      void start();
    }
  }, [
    selectionReady,
    canStart,
    active,
    voice.snapshot,
    conflict,
    uncertain,
    voice.error,
    voice.recovery,
  ]);
  useEffect(() => {
    if (
      !isConnected && active && !conflict && !uncertain &&
      !voice.recoverControlConnection()
    )
      void requestEnd();
  }, [isConnected]);
  useEffect(() => {
    if (!focused && active && !conflict && !uncertain) void requestEnd();
  }, [focused]);
  useEffect(() => {
    if (
      (endRequested ||
        ((confirmedEnd || userEndedCall) &&
          !restartIntent.current &&
          !restarting &&
          !restartNotice &&
          !voice.error &&
          !voice.recovery)) &&
      !ending &&
      !checking &&
      !conflict &&
      !uncertain &&
      !active &&
      terminal
    )
      closeOnce();
  }, [
    endRequested,
    confirmedEnd,
    userEndedCall,
    ending,
    checking,
    conflict,
    uncertain,
    active,
    terminal,
    voice.error,
    voice.recovery,
    restarting,
    restartNotice,
  ]);
  useEffect(() => {
    if (!preferencesVisible || !focused) setVoicePickerScope(undefined);
  }, [preferencesVisible, focused]);

  function closeOnce() {
    if (!mounted.current || closed.current) return;
    closed.current = true;
    cancelRestart();
    onClose();
  }
  function cancelRestart() {
    restartIntent.current = undefined;
    setRestart(undefined);
  }
  function queueRestart(sessionId: string, previousThread: string) {
    const intent: Restart = {
      scope: restartScope,
      sessionId,
      thread: previousThread,
      phase: "disconnecting",
    };
    restartIntent.current = intent;
    setRestart(intent);
    setRestartExpired(false);
    setRestartNotice(undefined);
    entry.current.attempted = true;
  }
  async function replaceCall() {
    if (
      !conflict ||
      endBusy.current ||
      checkBusy.current ||
      !restartContext.current.allowed ||
      restartContext.current.scope !== restartScope
    )
      return;
    queueRestart(conflict.id, voice.conflictThread ?? thread);
    endBusy.current = true;
    setEndingLocal(true);
    try {
      await voice.endConflict();
    } catch {
      cancelRestart();
    } finally {
      endBusy.current = false;
      if (mounted.current) setEndingLocal(false);
    }
  }
  function returnToText() {
    // An explicit End keeps this media owner alive until its bounded drain
    // finishes. Status reads may be left without ending a different call.
    if (endBusy.current || voice.endingConflict) return;
    closeOnce();
  }
  function preferences(
    mode: VoicePreferences["input_mode"],
    voiceId = nextVoice,
  ): VoicePreferences | undefined {
    if (
      !selectionReady ||
      !option?.available ||
      (voiceId && !option.voice.voices.some((row) => row.id === voiceId))
    )
      return;
    return resolveVoicePreferences(option, saved, {
      voice: voiceId,
      input_mode: mode,
    });
  }
  async function start() {
    const chosen = preferences(nextMode);
    if (!canStart || !option || !chosen) return false;
    entry.current.attempted = true;
    setCallSelection({ option, preferences: chosen });
    setBillingOpenError(false);
    setRestartNotice(undefined);
    return voice.start(chosen, option.voice.protocol, saved, option);
  }
  /** Closing voice ends the call; accepted agent tasks keep running. */
  async function requestEnd() {
    cancelRestart();
    if (endBusy.current || checkBusy.current || (uncertain && !conflict))
      return;
    if (!hasCall) {
      closeOnce();
      return;
    }
    endBusy.current = true;
    if (voice.holding) voice.hold(false);
    setEndRequested(true);
    setEndingLocal(true);
    try {
      // Keep the media owner mounted while bounded cleanup drains the call.
      // Returning to text does not prove that its remote slot has settled.
      if (conflict) await voice.endConflict();
      else await voice.end();
    } catch {
      // Recovery remains owned by the hook; a failed remote End must not trap
      // the user in voice after local audio has stopped.
    } finally {
      endBusy.current = false;
      if (mounted.current) setEndingLocal(false);
      closeOnce();
    }
  }
  async function checkStatus() {
    if (endBusy.current || checkBusy.current) return;
    checkBusy.current = true;
    setCheckingLocal(true);
    try {
      // Checking is read-only. It never substitutes for an explicit End.
      const confirmed = await voice.checkConflict();
      if (confirmed === true && !restartIntent.current) closeOnce();
    } finally {
      checkBusy.current = false;
      if (mounted.current) setCheckingLocal(false);
    }
  }
  async function savePreferences(
    mode: VoicePreferences["input_mode"],
    voiceId = nextVoice,
  ) {
    const chosen = preferences(mode, voiceId);
    if (!canChangePreferences || !chosen || saveBusy.current) return;
    saveBusy.current = true;
    setSavingPreferences(true);
    setPreferencesError(false);
    try {
      await environment.api.savePreferences(chosen);
      if (!mounted.current) return;
      setModeChoice(chosen.input_mode);
      setVoiceChoice(chosen.voice ?? undefined);
      void settings.refetch();
    } catch {
      if (mounted.current) setPreferencesError(true);
    } finally {
      saveBusy.current = false;
      if (mounted.current) setSavingPreferences(false);
    }
  }
  async function openBilling() {
    setBillingOpenError(false);
    try {
      await WebBrowser.openBrowserAsync(
        new URL("/billing", environment.origin).href,
      );
    } catch {
      setBillingOpenError(true);
    }
  }
  function review(acknowledgementId?: string) {
    if (voice.holding) voice.hold(false);
    onReview?.(acknowledgementId);
  }
  function taskRow(task: Task, index: number) {
    const detailsOpen = taskDetailsId === task.id;
    const hasDetails = !!(task.title?.trim() || task.progress?.detail.trim());
    return (
      <View key={task.id} style={styles.taskRow}>
        <View style={styles.taskHeader}>
          <Label style={styles.fill}>
            {translateApp("Task {{index}} · {{taskState}}", {
              index: index + 1,
              taskState: taskState(task),
            })}
          </Label>
          <View style={styles.taskActions}>
            {hasDetails ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={(detailsOpen ? translateApp("Hide details for task {{number}}", { number: index + 1 }) : translateApp("Show details for task {{number}}", { number: index + 1 }))}
                accessibilityState={{ expanded: detailsOpen }}
                onPress={() => {
                  if (voice.holding) voice.hold(false);
                  setTaskDetailsId(detailsOpen ? undefined : task.id);
                }}
                style={styles.taskDetailsButton}
              >
                <Label muted>{detailsOpen ? translateApp("Hide details")
                    : translateApp("Details")}</Label>
              </Pressable>
            ) : null}
            {task.state === "awaiting_confirmation" && onReview ? (
              <ActionButton
                label={translateApp("Review in chat")}
                variant="secondary"
                compact
                onPress={() => review(task.pending_acknowledgement_ids[0])}
              />
            ) : null}
            {task.state === "queued" || task.state === "claimed" ? (
              <ActionButton
                label={translateApp("Stop task")}
                variant="secondary"
                compact
                onPress={() => void voice.stopTask(task.id)}
              />
            ) : null}
          </View>
        </View>
        {detailsOpen ? (
          <View style={styles.taskDetails}>
            {task.title?.trim() ? (
              <>
                <Label muted style={styles.taskState}>
                  {translateApp("Request from voice assistant")}
                </Label>
                <Label selectable>{task.title}</Label>
              </>
            ) : null}
            {task.progress?.detail.trim() ? (
              <Label muted selectable style={styles.taskState}>
                {task.progress.detail}
              </Label>
            ) : null}
          </View>
        ) : null}
      </View>
    );
  }
  function closePreferences() {
    pickerContext.current.allowed = false;
    setVoicePickerScope(undefined);
    setLocalPreferencesOpen(false);
    onPreferencesClose?.();
  }
  const quiet = { color: colors.textTertiary };
  const controlsBlocked =
    voice.starting ||
    voice.reconnecting ||
    confirmingEnd ||
    !!conflict ||
    uncertain ||
    checking ||
    ending;
  const returnToChat = confirmingEnd || uncertain || checking;
  const endDisabled = ending;
  const canChangeInputMode =
    !!callSelection &&
    currentOption?.voice.protocol === "openai_live" &&
    voice.connected &&
    session?.state === "active" &&
    focused &&
    isConnected &&
    !controlsBlocked &&
    !restarting;
  // A retained press must not change a later call or media attempt.
  const inputModeScope = `${session?.id}:${voice.mediaAttempt}`;
  const inputModeContext = useRef({
    allowed: canChangeInputMode,
    scope: inputModeScope,
    mode: inputMode,
  });
  inputModeContext.current = {
    allowed: canChangeInputMode,
    scope: inputModeScope,
    mode: inputMode,
  };
  function changeInputMode(mode: VoicePreferences["input_mode"]) {
    const current = inputModeContext.current;
    if (
      !mounted.current ||
      !current.allowed ||
      endBusy.current ||
      checkBusy.current ||
      current.scope !== inputModeScope ||
      current.mode === mode ||
      !voice.setInputMode(mode)
    )
      return;
    current.mode = mode;
    setCallSelection((selection) =>
      selection && {
        ...selection,
        preferences: { ...selection.preferences, input_mode: mode },
      },
    );
  }
  const showRecovery =
    !ending && (confirmingEnd || !!conflict || uncertain || checking);
  const showPreCall = !active && !showRecovery && !ending && !confirmingEnd;
  // The microphone and hold controls exist only while a live call accepts them.
  const talkReady = voice.connected && !controlsBlocked;
  const holdSurface = talkReady && inputMode === "push_to_talk" && !muted;
  // Use live audio gates and task state; retained captions cannot imply speech.
  const auraPhase: VoiceAuraPhase =
    !focused || !isConnected || terminal || ending || showRecovery || restarting
      ? "resting"
      : voice.starting || voice.reconnecting
        ? "connecting"
        : !voice.connected
          ? "resting"
          : outputActive
            ? "speaking"
            : muted || session?.input_muted
              ? "muted"
              : running
                ? "thinking"
                : listening
                  ? "listening"
                  : "resting";
  return (
    <>
      {voice.media ? (
        <VoiceMediaBridge
          key={thread + ":" + voice.mediaAttempt}
          media={voice.media}
          protocol={voice.mediaProtocol}
          origin={environment.origin}
        />
      ) : null}
      <VoiceConversationFrame
        phase={auraPhase}
        input={levels.input}
        output={levels.output}
        reducedMotion={reducedMotion}
      >
        {avatarsEnabled && agent ? (
          <VoiceRippleBanner
            config={resolveAvatar(agent)}
            kind={agent.kind}
            name={agentName}
            status={status}
            inputAccepting={listening}
            outputPlaying={outputActive}
            outputLevel={levels.output}
          />
        ) : null}
        {/* Mirrors the dictation row: a slim status line, then one 44pt row
            with the microphone, the listening mode, a live level line and End.
            In Hold to talk the whole area is the hold target; its own buttons
            (End, mode, preferences) still take their touches first. */}
        <Pressable
          testID="voice-hold-surface"
          // Its children stay individually accessible; the hint below is the
          // accessible Hold to talk control.
          accessible={false}
          accessibilityLabel={translateApp(
            "Voice conversation with {{name}}",
            { name: agentName },
          )}
          disabled={!holdSurface || microphoneBlocked}
          // A thumb drifting while it holds must not cut the speaker off.
          pressRetentionOffset={HOLD_RETENTION}
          onPressIn={holdSurface ? () => voice.hold(true) : undefined}
          onPressOut={holdSurface ? () => voice.hold(false) : undefined}
          onResponderTerminate={
            holdSurface ? () => voice.hold(false) : undefined
          }
          style={[
            styles.call,
            holdSurface && voice.holding
              ? { backgroundColor: colors.primaryTone.bg }
              : null,
          ]}
        >
          <View style={styles.callHeader}>
            {agent ? (
              <AgentAvatar
                agent={agent}
                size="md"
                mood={avatarMood}
                audioLevel={levels.output}
                animated
              />
            ) : null}
            <Text
              numberOfLines={1}
              accessibilityLiveRegion="polite"
              style={[styles.status, { color: colors.textPrimary }]}
            >
              {status}
            </Text>
            {session ? (
              <Text
                accessibilityLabel={translateApp("Call time {{duration}}", {
                  duration: duration,
                })}
                style={[styles.elapsed, quiet]}
              >
                {(muted && outputActive ? translateApp("{{duration}} · Microphone off", { duration: duration }) : duration)}
              </Text>
            ) : null}
            {preferencesOpen === undefined ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={translateApp("Voice preferences")}
                accessibilityState={{ expanded: preferencesVisible }}
                hitSlop={8}
                onPress={() => setLocalPreferencesOpen((value) => !value)}
                style={styles.headerAction}
              >
                <Ellipsis size={18} color={colors.textSecondary} />
              </Pressable>
            ) : null}
          </View>
          <View style={styles.callRow}>
            {talkReady && (inputMode === "automatic" || muted) ? (
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={muted ? translateApp("Unmute microphone")
                  : translateApp("Mute microphone")}
                accessibilityState={{ selected: muted }}
                onPress={() => void voice.mute(!muted)}
                style={({ pressed }) => [
                  styles.target,
                  { opacity: pressed ? 0.6 : 1 },
                ]}
              >
                <View
                  style={[
                    styles.circle,
                    muted
                      ? {
                          backgroundColor:
                            colors.dangerTone?.bg ?? colors.segmentTrack,
                          borderColor: "transparent",
                        }
                      : { borderColor: colors.controlBorder },
                  ]}
                >
                  {muted ? (
                    <MicOff size={17} color={colors.danger} />
                  ) : (
                    <Mic size={17} color={colors.textPrimary} />
                  )}
                </View>
              </Pressable>
            ) : null}
            {currentOption ? (
              <ModeChip
                mode={inputMode}
                fixed={currentOption.voice.protocol === "xai_realtime"}
                disabled={!canChangeInputMode}
                onSwitch={changeInputMode}
              />
            ) : null}
            {holdSurface ? (
              <View
                accessible
                accessibilityRole="button"
                accessibilityLabel={translateApp("Hold to talk")}
                accessibilityHint={translateApp(
                  "Press and hold to speak; release to stop sending audio",
                )}
                accessibilityState={{
                  disabled: microphoneBlocked,
                  selected: voice.holding,
                }}
                accessibilityActions={[
                  {
                    name: "activate",
                    label: voice.holding ? translateApp("Stop talking")
                      : translateApp("Start talking"),
                  },
                ]}
                onAccessibilityAction={(event) => {
                  if (
                    event.nativeEvent.actionName === "activate" &&
                    !microphoneBlocked
                  )
                    voice.hold(!voice.holding);
                }}
                style={[styles.meter, { opacity: microphoneBlocked ? 0.4 : 1 }]}
              >
                <Text
                  numberOfLines={1}
                  style={[
                    styles.holdHint,
                    {
                      color: voice.holding
                        ? colors.primaryTone.text
                        : colors.textSecondary,
                    },
                  ]}
                >
                  {voice.holding ? translateApp("Release to send")
                    : translateApp("Press and hold anywhere to speak")}
                </Text>
                {voice.holding ? (
                  <DictationWaveform
                    subscribe={levels.subscribeLevel}
                    height={22}
                    color={colors.primaryTone.text}
                  />
                ) : null}
              </View>
            ) : (
              <View style={styles.meter}>
                {voice.starting || voice.reconnecting || checking || ending || restarting ? (
                  <ActivityIndicator size="small" color={colors.textSecondary} />
                ) : voice.connected ? (
                  <DictationWaveform
                    subscribe={levels.subscribeLevel}
                    height={22}
                  />
                ) : null}
              </View>
            )}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={
                returnToChat
                  ? translateApp("Return to chat")
                  : conflict
                    ? translateApp("End existing call")
                    : hasCall
                      ? translateApp("End voice")
                      : translateApp("Return to chat")
              }
              accessibilityState={{ disabled: endDisabled }}
              disabled={endDisabled}
              onPress={() => (returnToChat ? returnToText() : void requestEnd())}
              style={({ pressed }) => [
                styles.target,
                { opacity: endDisabled ? 0.28 : pressed ? 0.7 : 1 },
              ]}
            >
              <View
                style={[
                  styles.circle,
                  styles.solidCircle,
                  { backgroundColor: colors.textPrimary },
                ]}
              >
                {returnToChat || !hasCall ? (
                  <X size={17} color={colors.bg} />
                ) : (
                  <PhoneOff size={16} color={colors.bg} />
                )}
              </View>
            </Pressable>
          </View>
        </Pressable>
        {showRecovery ? (
          <View style={styles.recovery}>
            <Label muted>
              {restarting
                ? translateApp(
                    "Disconnecting the previous call. Your new call will start once disconnection is confirmed.",
                  )
                : restartExpired
                  ? translateApp(
                      "The previous call is still disconnecting. Check its status and try again shortly.",
                    )
                  : checking
                    ? translateApp(
                        "Checking whether the previous call has ended. This does not reconnect your microphone.",
                      )
                    : confirmingEnd
                      ? translateApp(
                          "The previous call is finishing. A new call can start once it closes. You can continue with text.",
                        )
                      : conflict
                        ? voice.conflictThread &&
                          voice.conflictThread !== thread
                          ? translateApp(
                              "A voice call is open in another chat. Only one voice call can run at a time. End that call to start a new one here, or continue with text.",
                            )
                          : translateApp(
                              "A voice call is already open. Only one voice call can run at a time. End it to start a new one, or continue with text.",
                            )
                        : translateApp(
                            "The previous call's status has not been confirmed. Check whether it has ended before starting a new call, or continue with text.",
                          )}
            </Label>
            <View style={styles.recoveryActions}>
              {conflict && !restarting ? (
                <ActionButton
                  label={translateApp("End previous call and start here")}
                  compact
                  disabled={!canReplaceCall}
                  onPress={() => void replaceCall()}
                />
              ) : null}
              <ActionButton
                label={translateApp("Check call status")}
                variant="secondary"
                compact
                loading={checking}
                disabled={ending}
                onPress={() => void checkStatus()}
              />
              {!returnToChat ? (
                <ActionButton
                  label={translateApp("Return to chat")}
                  variant="secondary"
                  compact
                  disabled={ending}
                  onPress={returnToText}
                />
              ) : null}
            </View>
          </View>
        ) : null}
        {voice.recovery ? (
          <Card>
            <Notice message={voice.recovery.message} tone="error" />
            <ActionButton
              label={translateApp("Review billing on Web")}
              variant="secondary"
              onPress={openBilling}
            />
            {!hasCall ? (
              <ActionButton
                label={translateApp("Continue with text")}
                variant="secondary"
                onPress={closeOnce}
              />
            ) : null}
            <Pressable
              accessibilityRole="button"
              accessibilityLabel={
                showErrorDetails ? translateApp("Hide error details")
                  : translateApp("Show error details")
              }
              accessibilityState={{
                expanded: showErrorDetails,
              }}
              onPress={() => setShowErrorDetails((value) => !value)}
              style={styles.textButton}
            >
              <Label muted>
                {showErrorDetails ? translateApp("Hide error details")
                  : translateApp("Show error details")}
              </Label>
            </Pressable>
            {showErrorDetails ? <Label muted>{voice.error}</Label> : null}
          </Card>
        ) : voice.error ? (
          <Notice message={voice.error} tone="error" />
        ) : null}
        {restartNotice ? <Notice message={restartNotice} /> : null}
        {billingOpenError ? (
          <Notice
            message={translateApp(
              "Billing could not open. Visit Billing & Usage on the NyxID website to review your available credits and benefits.",
            )}
            tone="error"
          />
        ) : null}
        {!isConnected ? (
          <Notice message={translateApp(
              "You’re offline. Reconnect to start a voice call.",
            )}
          />
        ) : null}
        {session?.idle_warning && !terminal && !confirmingEnd ? (
          <Notice
            message={
              inputMode === "automatic"
                ? translateApp(
                    "The call will end soon because you haven’t spoken. Say something to continue.",
                  )
                : translateApp(
                    "The call will end soon because you haven’t spoken. Hold to talk to continue.",
                  )
            }
          />
        ) : null}
        {showPreCall ? (
          <>
            {options.isPending || settings.isPending ? (
              <ActivityIndicator
                accessibilityLabel={translateApp("Loading voice options")}
                color={colors.primary}
              />
            ) : null}
            {options.error || settings.error ? (
              <>
                <Notice
                  message={t(
                    options.error instanceof Error
                      ? options.error.message
                      : settings.error instanceof Error
                        ? settings.error.message
                        : translateApp("Voice options could not load."),
                  )}
                  tone="error"
                />
                <ActionButton
                  label={translateApp("Retry voice options")}
                  variant="secondary"
                  onPress={() => {
                    void options.refetch();
                    void settings.refetch();
                  }}
                />
              </>
            ) : null}
            {selectionReady && saved && !option ? (
              <Notice message={translateApp(
                  "Your saved voice source is no longer available for this chat. Reconnect it or update your voice source on Web before starting a call.",
                )}
              />
            ) : options.isSuccess && !choices.length ? (
              <Notice message={translateApp(
                  "No voice sources are available for this chat. Voice needs an eligible connected provider or platform connection.",
                )}
              />
            ) : null}
            {option && !option.available ? (
              <Notice
                message={
                  option.unavailable_reason ??
                  translateApp(
                    "Voice is unavailable. Reconnect your provider and try again.",
                  )
                }
              />
            ) : null}
            {missingVoice ? (
              <Notice
                message={translateApp(
                  "Your saved voice ({{nextVoice}}) is no longer available. Choose a voice in Voice preferences before starting a call.",
                  { nextVoice: nextVoice },
                )}
              />
            ) : null}
          </>
        ) : null}
        {voice.microphonePermission && showPreCall ? (
          <ActionButton
            label={t("Open Settings")}
            variant="secondary"
            compact
            onPress={voice.openSettings}
          />
        ) : null}
        {needsRetry &&
        showPreCall &&
        (!voice.microphonePermission ||
          voice.microphonePermission.canAskAgain) ? (
          <ActionButton
            label={
              voice.connectedAt === undefined
                ? translateApp("Try again")
                : translateApp("Start a new call")
            }
            variant="secondary"
            compact
            disabled={!canStart}
            onPress={() => void start()}
          />
        ) : null}
        {tasks.length ? (
          <Pressable
            accessibilityRole="button"
            accessibilityLabel={
              tasksOpen ? translateApp("Hide agent tasks")
                : translateApp("Show agent tasks")
            }
            accessibilityState={{ expanded: tasksOpen }}
            onPress={() => {
              if (voice.holding) voice.hold(false);
              setTaskDetailsId(undefined);
              setTasksOpen((value) => !value);
            }}
            style={[
              styles.taskChip,
              {
                backgroundColor: needsOk
                  ? colors.warningTone.bg
                  : !running && failedTasks
                    ? colors.dangerTone.bg
                    : colors.segmentTrack,
              },
            ]}
          >
            {running ? (
              <ActivityIndicator size="small" color={colors.textSecondary} />
            ) : null}
            <Text
              style={[
                styles.controlText,
                {
                  color: needsOk
                    ? colors.warningTone.text
                    : !running && failedTasks
                      ? colors.dangerTone.text
                      : colors.textPrimary,
                },
              ]}
            >
              {taskActivity}
            </Text>
          </Pressable>
        ) : null}
        {tasksOpen && tasks.length ? (
          <ScrollView
            accessibilityLabel={translateApp("Agent tasks")}
            style={[styles.tray, { backgroundColor: colors.segmentTrack }]}
            contentContainerStyle={styles.trayContent}
            {...railIndicator}
          >
            <Label>{translateApp("Task activity")}</Label>
            {tasks.map(taskRow)}
            {running || needsOk ? (
              <Label muted style={styles.footnote}>
                {running
                  ? translateApp(
                      "Tasks can continue after the call ends. Stop a task to cancel it.",
                    )
                  : translateApp(
                      "Review the pending request in chat to continue.",
                    )}
              </Label>
            ) : null}
          </ScrollView>
        ) : null}
        {preferencesVisible ? (
          <View
            style={[styles.preferences, { borderColor: colors.composerBorder }]}
          >
            <View style={styles.preferencesHeader}>
              <Label>{translateApp("Voice preferences")}</Label>
              <IconButton
                label={translateApp("Close voice preferences")}
                onPress={closePreferences}
              >
                <X size={18} color={colors.textPrimary} />
              </IconButton>
            </View>
            <ScrollView
              accessibilityLabel={translateApp("Voice preferences")}
              style={styles.preferencesScroll}
              contentContainerStyle={styles.trayContent}
              {...railIndicator}
            >
              {!currentOption ? (
                <Label muted>{translateApp("Voice source unavailable")}</Label>
              ) : voice.connected && currentVoice !== nextVoice ? (
                <Label
                  muted
                >{translateApp("Current call: {{label}}", {
                    label: voiceLabel ?? "Default voice",
                  })}</Label>
              ) : null}
              <Label muted style={styles.footnote}>
                {translateApp("Changes apply to your next call.")}
              </Label>
              {option ? (
                <SettingsRow
                  label={translateApp("Voice")}
                  value={
                    option.voice.voices.find((row) => row.id === nextVoice)
                      ?.label ??
                    (missingVoice ? translateApp("Unavailable")
                      : translateApp("Choose a voice"))
                  }
                  disabled={!canChangePreferences}
                  accessibilityHint={translateApp(
                    "Choose the voice for your next call",
                  )}
                  accessibilityState={{
                    expanded: voicePickerScope === selectionScope,
                  }}
                  onPress={() => {
                    if (!canChangePreferences || !focused) return;
                    // A held accessibility PTT toggle must not keep capturing
                    // behind a modal that hides its release control.
                    if (voice.holding) voice.hold(false);
                    voicePickerContent.current = {
                      options: option.voice.voices.map((row) => ({
                        value: row.id,
                        label: row.label,
                      })),
                      value: nextVoice ? [nextVoice] : [],
                    };
                    setVoicePickerScope(selectionScope);
                  }}
                />
              ) : null}
              {option && !isGrok ? (
                <ModeSwitch
                  accessibilityLabel={translateApp(
                    "Listening mode for next call",
                  )}
                  value={nextMode}
                  disabled={!canChangePreferences}
                  labels={{
                    automatic: translateApp("Hands-free mode"),
                    push_to_talk: translateApp("Hold to talk mode"),
                  }}
                  onChange={(mode) => void savePreferences(mode)}
                />
              ) : isGrok ? (
                <Label muted>
                  {translateApp("Grok supports Hold to talk.")}
                </Label>
              ) : null}
              {savingPreferences ? (
                <ActivityIndicator
                  accessibilityLabel={translateApp("Saving voice preferences")}
                  color={colors.primary}
                />
              ) : null}
              {preferencesError ? (
                <Notice
                  message={translateApp(
                    "Voice preferences could not be saved. Try again.",
                  )}
                  tone="error"
                />
              ) : null}
              {voice.connected ? (
                <View style={styles.recoveryActions}>
                  <ActionButton
                    label={
                      voice.speakerMuted ? translateApp("Enable speaker")
                        : translateApp("Mute speaker")
                    }
                    variant="secondary"
                    compact
                    onPress={() => voice.muteSpeaker(!voice.speakerMuted)}
                  />
                  <ActionButton
                    label={translateApp("No sound? Resume audio")}
                    variant="secondary"
                    compact
                    onPress={() => void voice.resumeAudio()}
                  />
                </View>
              ) : null}
              <Pressable
                accessibilityRole="button"
                accessibilityLabel={
                  pricingOpen ? translateApp("Hide voice pricing")
                    : translateApp("View voice pricing")
                }
                accessibilityState={{ expanded: pricingOpen }}
                onPress={() => setPricingOpen((value) => !value)}
                style={styles.textButton}
              >
                <Label muted>
                  {pricingOpen ? translateApp("Hide voice pricing")
                    : translateApp("View voice pricing")}
                </Label>
              </Pressable>
              {pricingOpen && currentOption ? (
                <Label muted style={styles.footnote}>
                  {voiceTariff(currentOption)}
                </Label>
              ) : null}
            </ScrollView>
          </View>
        ) : null}
      </VoiceConversationFrame>
      {preferencesVisible && focused && voicePickerScope === selectionScope ? (
        <WorkspaceSelectionSheet
          key={selectionScope}
          scopeKey={selectionScope}
          label={translateApp("Voice")}
          title={translateApp("Choose voice")}
          presentationStyle="overFullScreen"
          keepOpenWhenDisabled
          description={translateApp("Changes apply to your next call.")}
          options={voicePickerContent.current.options}
          value={voicePickerContent.current.value}
          disabled={!canChangePreferences}
          onChange={(values) => {
            if (
              !mounted.current ||
              !pickerContext.current.allowed ||
              pickerContext.current.scope !== selectionScope ||
              values.length !== 1
            )
              return;
            void savePreferences(nextMode, values[0]);
          }}
          onClose={() => {
            pickerContext.current.allowed = false;
            setVoicePickerScope(undefined);
          }}
        />
      ) : null}
    </>
  );
}

function IconButton({
  label,
  selected = false,
  onPress,
  children,
}: {
  label: string;
  selected?: boolean;
  onPress: () => void;
  children: ReactNode;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={label}
      accessibilityState={{ selected }}
      onPress={onPress}
      style={[
        styles.icon,
        {
          backgroundColor: selected
            ? (colors.dangerTone?.bg ?? colors.segmentTrack)
            : colors.segmentTrack,
        },
      ]}
    >
      {children}
    </Pressable>
  );
}
type InputMode = VoicePreferences["input_mode"];
const INPUT_MODES = ["automatic", "push_to_talk"] as const satisfies readonly InputMode[];
const HOLD_RETENTION = { top: 48, bottom: 48, left: 48, right: 48 };

/** One segmented switch for the listening mode: a single track, one raised
 * choice, radio semantics. Each mode carries an icon; large text may wrap. */
function ModeSwitch({
  accessibilityLabel,
  value,
  disabled,
  labels,
  accessibilityLabels = labels,
  onChange,
}: {
  accessibilityLabel: string;
  value: InputMode;
  disabled: boolean;
  labels: Record<InputMode, string>;
  accessibilityLabels?: Record<InputMode, string>;
  onChange: (mode: InputMode) => void;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  return (
    <View
      accessibilityRole="radiogroup"
      accessibilityLabel={accessibilityLabel}
      style={[
        styles.modeTrack,
        {
          backgroundColor: colors.segmentTrack,
          opacity: disabled ? 0.5 : 1,
        },
      ]}
    >
      {INPUT_MODES.map((mode) => {
        const selected = value === mode;
        const tint = selected ? colors.textPrimary : colors.textSecondary;
        const Icon = mode === "automatic" ? AudioLines : Hand;
        return (
          <Pressable
            key={mode}
            accessibilityRole="radio"
            accessibilityLabel={accessibilityLabels[mode]}
            accessibilityState={{ checked: selected, selected, disabled }}
            disabled={disabled}
            onPress={() => onChange(mode)}
            style={[
              styles.modeSegment,
              selected && [
                styles.modeSelected,
                { backgroundColor: colors.segmentSelected },
              ],
            ]}
          >
            <Icon size={15} color={tint} />
            <Text
              numberOfLines={2}
              style={[styles.controlText, styles.modeText, { color: tint }]}
            >
              {labels[mode]}
            </Text>
          </Pressable>
        );
      })}
    </View>
  );
}
/** The current call's listening mode as quiet text, like dictation's language
 * label. One tap switches modes; Grok shows its fixed mode without the switch. */
function ModeChip({
  mode,
  fixed,
  disabled,
  onSwitch,
}: {
  mode: InputMode;
  fixed: boolean;
  disabled: boolean;
  onSwitch: (mode: InputMode) => void;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  const next: InputMode = mode === "automatic" ? "push_to_talk" : "automatic";
  const Icon = mode === "automatic" ? AudioLines : Hand;
  const label =
    mode === "automatic" ? translateApp("Hands-free") : translateApp("Hold to talk");
  return (
    <Pressable
      accessibilityRole="button"
      accessibilityLabel={translateApp("Listening mode for this call")}
      accessibilityValue={{ text: label }}
      accessibilityHint={
        fixed
          ? translateApp("Grok supports Hold to talk.")
          : next === "automatic"
            ? translateApp("Use hands-free for this call")
            : translateApp("Use Hold to talk for this call")
      }
      accessibilityState={{ disabled: disabled || fixed }}
      disabled={disabled || fixed}
      hitSlop={6}
      onPress={() => onSwitch(next)}
      style={({ pressed }) => [
        styles.modeChip,
        { opacity: disabled && !fixed ? 0.4 : pressed ? 0.6 : 1 },
      ]}
    >
      <Icon size={14} color={colors.textSecondary} />
      <Text
        numberOfLines={1}
        style={[styles.modeChipText, { color: colors.textSecondary }]}
      >
        {label}
      </Text>
      {fixed ? null : <ChevronsUpDown size={12} color={colors.textTertiary} />}
    </Pressable>
  );
}
/** Restore the original halo around the current controls and notices. */
function VoiceConversationFrame({
  children,
  ...aura
}: ComponentProps<typeof VoiceComposerAura>) {
  return (
    <VoiceComposerAura {...aura}>
      <ChatComposerFrame style={styles.frame} bounce={false}>
        {children}
      </ChatComposerFrame>
    </VoiceComposerAura>
  );
}

const styles = StyleSheet.create({
  fill: { flex: 1 },
  frame: { paddingHorizontal: 14, paddingVertical: 12, gap: 10 },
  // Bleeds slightly so the held tint reaches close to the composer edge.
  call: { gap: 2, borderRadius: 18, margin: -6, padding: 6 },
  callHeader: {
    flexDirection: "row",
    alignItems: "center",
    gap: 8,
    minHeight: 28,
    paddingLeft: 6,
  },
  status: {
    flex: 1,
    minWidth: 0,
    fontFamily: fonts.bodySemi,
    fontSize: 13,
    lineHeight: 18,
  },
  headerAction: {
    width: 32,
    height: 28,
    alignItems: "center",
    justifyContent: "center",
  },
  callRow: { flexDirection: "row", alignItems: "center", minHeight: 44 },
  target: {
    width: 44,
    height: 44,
    alignItems: "center",
    justifyContent: "center",
  },
  circle: {
    width: 34,
    height: 34,
    borderRadius: 17,
    borderWidth: StyleSheet.hairlineWidth,
    alignItems: "center",
    justifyContent: "center",
  },
  solidCircle: { borderWidth: 0 },
  modeChip: {
    maxWidth: "40%",
    minHeight: 44,
    flexDirection: "row",
    alignItems: "center",
    gap: 4,
    paddingHorizontal: 6,
  },
  modeChipText: {
    flexShrink: 1,
    fontFamily: fonts.bodySemi,
    fontSize: 12,
    lineHeight: 16,
  },
  meter: {
    flex: 1,
    minWidth: 0,
    minHeight: 44,
    flexDirection: "row",
    alignItems: "center",
    paddingHorizontal: 8,
  },
  holdHint: {
    flexShrink: 1,
    fontFamily: fonts.body,
    fontSize: 13,
    lineHeight: 18,
  },
  elapsed: { fontFamily: fonts.mono, fontSize: 11, lineHeight: 16 },
  icon: {
    width: 44,
    height: 44,
    borderRadius: 22,
    alignItems: "center",
    justifyContent: "center",
  },
  modeTrack: { flexDirection: "row", padding: 2, gap: 2, borderRadius: 12 },
  modeSegment: {
    flex: 1,
    minWidth: 0,
    minHeight: 40,
    borderRadius: 10,
    paddingHorizontal: 8,
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "center",
    gap: 6,
  },
  modeSelected: {
    shadowColor: "#000",
    shadowOpacity: 0.12,
    shadowRadius: 4,
    shadowOffset: { width: 0, height: 2 },
    elevation: 2,
  },
  modeText: { flexShrink: 1, textAlign: "center" },
  controlText: { fontFamily: fonts.bodySemi, fontSize: 12, lineHeight: 17 },
  recovery: { gap: 10 },
  recoveryActions: { flexDirection: "row", flexWrap: "wrap", gap: 8 },
  taskChip: {
    alignSelf: "flex-start",
    minHeight: 44,
    borderRadius: 16,
    paddingHorizontal: 10,
    flexDirection: "row",
    alignItems: "center",
    gap: 7,
  },
  tray: { maxHeight: 200, borderRadius: 14 },
  trayContent: { gap: 10, padding: 8 },
  taskRow: { gap: 6 },
  taskHeader: {
    flexDirection: "row",
    flexWrap: "wrap",
    alignItems: "center",
    gap: 8,
  },
  taskActions: { flexDirection: "row", flexWrap: "wrap", gap: 8 },
  taskDetailsButton: {
    minHeight: 44,
    paddingHorizontal: 8,
    justifyContent: "center",
  },
  taskDetails: { gap: 4 },
  taskState: { fontSize: 12 },
  preferences: {
    borderTopWidth: StyleSheet.hairlineWidth,
    paddingTop: 8,
    gap: 4,
  },
  preferencesHeader: {
    flexDirection: "row",
    alignItems: "center",
    justifyContent: "space-between",
  },
  preferencesScroll: { maxHeight: 260 },
  textButton: { minHeight: 44, justifyContent: "center" },
  footnote: { fontFamily: fonts.body, fontSize: 12, lineHeight: 17 },
});
