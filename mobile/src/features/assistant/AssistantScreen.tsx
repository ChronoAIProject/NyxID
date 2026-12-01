import { AttachmentSourcePicker } from "./AttachmentSourcePicker";
import { localizedError } from "../../i18n/localizedError";
import { useLocalizedState } from "../../i18n/useLocalizedState";
import { SafeAreaView, useSafeAreaInsets } from "react-native-safe-area-context";
import { AssistantRightPanel } from "./AssistantRightPanel";
import {
  RightPanelProvider,
  RightPanelRegistration,
  RightPanelSlot,
} from "../../components/workspace/WorkspaceRightPanel";
import { translateApp, appLocale } from "../../i18n/appTranslation";
import {
  groupVoiceMessages,
  voiceMessageIndex,
  type GroupedVoiceMessage,
} from "./voice/voiceMessageGroups";
import {
  ChatComposerDock,
  ChatIconButton as IconButton,
  ChatMessageTurn,
  ChatTranscriptSeparator,
  chatSurfaceStyles,
} from "./ChatSurface";
import { TranscriptViewport } from "./TranscriptViewport";
import { useLaunchInput } from "../../lib/performance/launchPerformance";
import { useChatNativeFrames } from "../../lib/performance/useNativePerformance";
import { ChatComposerInput, ChatComposerToolbar } from "./ChatComposerInput";
import { useReducedMotion } from "../../lib/accessibility/useReducedMotion";
import {
  AssistantApprovalCard,
  AssistantWaitingNote,
} from "./AssistantPendingState";
import {
  moodInputFor,
  settledReplyOf,
  useAgentMood,
} from "./agentMood";
import { AssistantSystemMessage } from "./AssistantSystemMessage";
import { useOwnNyxBotIdentity } from "../../lib/avatars/useOwnNyxBot";
import { AssistantLinkContext } from "./AssistantLinkContext";
import { AssistantComposerSettings } from "./AssistantComposerSettings";
import { useComposerConnection } from "./useComposerConnection";
import { useAssistantGuidance } from "./useAssistantGuidance";
import { ComposerConnectionPicker } from "./ComposerConnectionPicker";
import { transcriptColumnStyle } from "../display/chatLayout";
import { newAssistantChatParams } from "../../app/assistantChatParams";
import { assistantDraftKey, assistantDraftStore } from "./assistantDraftStore";
import { SkeletonRows } from "../../components/Skeleton";
import { WorkspaceAgentPicker } from "../../components/workspace/WorkspaceAgentPicker";
import { ChatHeaderActions } from "./ChatHeaderActions";
import { workspaceSidebarLayout } from "../../components/workspace/workspacePushState";
import {
  useNotificationIndicator,
  useNotificationRuntime,
  useVisibleThreadRead,
} from "../notifications/useNotifications";
import {
  ChatHeaderFrame,
  ChatIdentity,
  chatThreadInfo,
} from "./ChatIdentityHeader";
import { useChatColumn } from "../display/ChatLayoutContext";
import { MachineToolCard } from "../machines/MachineToolCard";
import { AgentAvatar } from "../../components/AgentAvatar";
import {
  ScrollEdgeFades,
  useScrollEdges,
} from "../../components/workspace/ScrollEdgeFades";
import {
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import {
  AccessibilityInfo,
  Alert,
  FlatList,
  findNodeHandle,
  Keyboard,
  Modal,
  Platform,
  ScrollView,
  StyleSheet,
  Text,
  View,
  useWindowDimensions,
} from "react-native";
import { useIsFocused, useNavigation } from "@react-navigation/native";
import { useQuery } from "@tanstack/react-query";
import type { NativeStackNavigationOptions } from "@react-navigation/native-stack";
import * as WebBrowser from "expo-web-browser";
import { AssistantReplyBody } from "./AssistantReplyBody";
import { AssistantTurnPerformance } from "./assistantTurnPerformance";
import {
  beginPerformanceSample,
  submitPerformanceSample,
  subscribePerformanceConsent,
} from "../../lib/performance/metrics";
import { RotateCcw, X } from "lucide-react-native";
import type {
  AssistantParams,
  WorkspaceNavigationProp,
} from "../../app/navigationTypes";
import {
  useWorkspaceBack,
  useWorkspaceColumnHeader,
  WorkspaceHeaderVisibility,
} from "../../app/WorkspaceHeader";
import {
  openWorkspaceSheetAction,
  openWorkspacePageAction,
  workspaceNavigateAction,
} from "../../app/navigationHierarchy";
import {
  WorkspacePage,
  ActionButton,
  Card,
  Label,
  Notice,
} from "../../components/workspace/WorkspaceUI";
import { useTheme } from "../../theme/ThemeContext";
import { conversationTitle } from "../../components/workspace/workspaceChatListModel";
import { useAppLanguage } from "../../i18n/LanguageProvider";
import { withVoiceRequestDeadline } from "./voice/voiceRequestDeadline";
import { chatBubbleColors } from "../../theme/chatAppearance";
import { fonts } from "../../theme/designTokens";
import {
  CENTERED_SHEET_MIN_WIDTH,
  workspaceHeaderRightPadding,
  workspaceRightPanelLayout,
  workspaceStatusCluster,
  workspaceHeaderBand,
  workspaceSheetRailReserve,
} from "../../components/workspace/workspaceLayout";
import {
  WorkspaceSheetSurface,
  type WorkspaceSheetHandle,
} from "../../components/workspace/WorkspaceSheetSurface";
import {
  WorkspaceCornerSensorContext,
  WorkspaceQuickRailContext,
} from "../../components/workspace/WorkspaceLayoutContext";

import type { AssistantAgent } from "../agents/agentContracts";
import { useAssistant } from "./useAssistant";
import { NyxBotHome, NyxBotHomePanel } from "./NyxBotHome";
import { showNyxBotHome } from "./nyxBotHomeModel";
import { chatAgentLabel } from "./assistantAgentContext";
import { liveReplyText } from "./assistantStream";
import {
  ASSISTANT_SEND_PRESS_GRACE_MS,
  createAssistantComposerPressGuard,
} from "./assistantComposerPress";
import { submitAssistantDraft } from "./assistantComposerDraft";
import { AssistantActivityDisclosure } from "./AssistantActivityDisclosure";
import { AssistantAcknowledgements } from "./AssistantAcknowledgements";
import type { RevealReviewTarget } from "./AssistantReviewTarget";
import { revealAssistantReviewTarget } from "./reviewTargetGeometry";
import {
  AssistantBanner,
  AssistantConnectionBanner,
  AssistantErrorNotice,
  JumpToLatest,
} from "./AssistantBanner";
import { sanitizeAssistantMessageContent } from "./assistantChatContent";
import { isReported } from "../../lib/api/replyReportTransport";
import { AssistantMessageFooter } from "./AssistantMessageFooter";
import { AssistantAttachmentView } from "./AssistantAttachmentView";
import { AssistantPendingUploads } from "./AssistantPendingUploads";
import { ComposerSubmitButton } from "./ChatComposer";
import { ComposerDictationFrame } from "./ComposerDictation";
import { AssistantMentionInput } from "./AssistantMentionInput";
import { useAssistantUploads } from "./useAssistantUploads";
import { appendDictation, useComposerDictation } from "./useComposerDictation";
import { AssistantCmaOperation } from "./AssistantCmaOperation";
import { AssistantAcknowledgementCard } from "./AssistantAcknowledgementCard";
import { AssistantSkillProposal } from "./AssistantSkillProposal";
import { AssistantSkillRun } from "./AssistantSkillRun";
import {
  placeSkillRows,
  skillActionLines,
  type SkillBlock,
} from "./assistantSkillPlacement";
import { skillActionText } from "./assistantSkillCopy";
import { useAssistantSkillActions } from "./useAssistantSkillActions";
import { AssistantTurnStatus } from "./AssistantTurnStatus";
import {
  AssistantMessageNotices,
  QuietButton,
} from "./AssistantMessageNotices";
import { contextResetCopy, steeringNotice } from "./assistantTurnPresentation";
import { NativeAuthoredSkillReview } from "../plugins/NativeAuthoredSkillReview";
import { parseAutomationLink } from "../automations/automationLinks";
import { getFrontendUrl, firstPartyFrontendUrls } from "../../lib/env";
import { useTranscriptScrollFollow } from "./useTranscriptScrollFollow";
import { AssistantVoiceConversation } from "./voice/AssistantVoiceConversation";
import {
  mergeVoiceTranscript,
  retainVoiceSnapshot,
  voiceTranscriptLabel,
  type VoiceTranscriptMessage,
} from "./voice/voiceTranscript";
import type { VoiceSnapshot } from "./voice/voiceContracts";
import {
  NATIVE_VOICE_ENTRY_ENABLED,
  composerTrailingControl,
} from "./voice/voiceSelection";
import { assistantVoiceFeatures } from "../../lib/api/assistantVoiceApi";
import { assistantApi } from "../../lib/api/assistantApi";
import { assistantUploadsApi } from "../../lib/api/assistantUploadsApi";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { safeAssistantLinkUrl } from "./assistantMarkdown";
import { retryInput } from "./assistantState";
import type { AssistantAcknowledgement } from "./assistantTypes";
import {
  useRailScrollIndicator,
  WorkspaceRailMotionContext,
} from "../../components/workspace/workspaceFloatingInset";

type AssistantScreenProps = {
  contextual?: boolean;
  route?: {
    params?: AssistantParams;
  };
};

function dismissKeyboardForVoice(signal: AbortSignal): Promise<void> {
  return new Promise((resolve, reject) => {
    let settled = false;
    let subscription: ReturnType<typeof Keyboard.addListener> | undefined;
    let timeout: ReturnType<typeof setTimeout> | undefined;
    const finish = (error?: Error) => {
      if (settled) return;
      settled = true;
      subscription?.remove();
      clearTimeout(timeout);
      signal.removeEventListener("abort", aborted);
      if (error) reject(error);
      else resolve();
    };
    const aborted = () => finish(localizedError("Voice start was cancelled."));
    try {
      // Keep the text input mounted until Android confirms the IME is hidden,
      // before the voice WebView can take focus away from that input.
      subscription = Keyboard.addListener("keyboardDidHide", () => finish());
      timeout = setTimeout(
        () => finish(localizedError("Voice could not open. Try again.")),
        1500,
      );
      signal.addEventListener("abort", aborted, { once: true });
      if (signal.aborted) aborted();
      else if (!Keyboard.isVisible()) finish();
      else Keyboard.dismiss();
    } catch {
      finish(localizedError("Voice could not open. Try again."));
    }
  });
}

async function createVoiceDraft(
  agentId: string | undefined,
  signal: AbortSignal,
) {
  const request = new AbortController();
  const cancel = () => request.abort(signal.reason);
  if (signal.aborted) cancel();
  else signal.addEventListener("abort", cancel, { once: true });
  try {
    return await withVoiceRequestDeadline(request, () =>
      assistantUploadsApi.createDraft(agentId, request.signal),
    );
  } catch (cause) {
    if (
      cause &&
      typeof cause === "object" &&
      "name" in cause &&
      cause.name === "VoiceRequestTimeoutError"
    )
      throw localizedError("Voice could not open. Try again.");
    throw cause;
  } finally {
    signal.removeEventListener("abort", cancel);
  }
}

export function AssistantScreen({
  route,
  contextual = false,
}: AssistantScreenProps) {
  const railIndicator = useRailScrollIndicator();
  useAppLanguage();
  const navigation = useNavigation<WorkspaceNavigationProp>();
  const focused = useIsFocused();
  const turnPerformance = useRef<AssistantTurnPerformance | undefined>(undefined);
  const linkHost = useContext(AssistantLinkContext);
  const { colors, mode, bubblePalette } = useTheme();
  const { width: windowWidth, fontScale } = useWindowDimensions();
  const narrowHeader = !workspaceSidebarLayout(windowWidth).persistent;
  // The Duo's rail (folded or unfolded) carries New chat, Notifications, Scan
  // QR and Recent chats, and this chat's bar controls (it has no bar there).
  const quickRail = useContext(WorkspaceQuickRailContext);
  const fullScreen = useContext(WorkspaceRailMotionContext)?.fullScreen ?? false;
  const columnHeader = quickRail && !fullScreen;
  const { t } = useAppLanguage();
  const bubble = chatBubbleColors(mode, bubblePalette);
  const chatColumn = useChatColumn();
  const transcriptEdges = useScrollEdges();
  const adoptedId = useRef<string | undefined>(undefined);
  const assistant = useAssistant(
    route?.params?.conversationId,
    route?.params?.agentId,
    (id) => {
      if (route?.params?.conversationId === id) return;
      adoptedId.current = id;
      navigation.setParams({
        conversationId: id,
        messageId: undefined,
        acknowledgementId: undefined,
        home: false,
        draft: false,
        draftId: undefined,
        openLatest: false,
      });
    },
    route?.params?.acknowledgementId,
  );
  const draftKey = assistantDraftKey(
    route?.params?.agentId,
    route?.params?.conversationId,
    route?.params?.draftId,
    (route?.params?.home === true && !route.params.draft) || !route?.params,
  );
  const draftOwner = useRef(draftKey);
  const [draft, setDraft] = useState(
    () => assistantDraftStore.get<string>(`text:${draftKey}`) ?? "",
  );
  const [composerGeneration, setComposerGeneration] = useState(0);
  const draftRevision = useRef(0);
  function updateDraft(value: string) {
    draftRevision.current += 1;
    assistantDraftStore.set(`text:${draftOwner.current}`, value);
    setDraft(value);
  }
  const [sheet, setSheet] = useState<"agents" | "permissions">();
  const [localError, setLocalError] = useLocalizedState<string>();
  const [voiceThread, setVoiceThread] = useState<string>();
  const [voicePreferencesOpen, setVoicePreferencesOpen] = useState(false);
  const [voiceTranscript, setVoiceTranscript] = useState<{
    thread: string;
    epoch: number;
    snapshot: VoiceSnapshot;
  }>();
  const [openingVoice, setOpeningVoice] = useState(false);
  const voiceOpening = useRef<AbortController | undefined>(undefined);
  const composerPress = useRef(createAssistantComposerPressGuard());
  const [stopProtected, setStopProtected] = useState(false);
  const transcript = useRef<FlatList<VoiceTranscriptMessage>>(null);
  const transcriptViewport = useRef<View>(null);
  const transcriptOffset = useRef(0);
  useEffect(() => {
    transcriptOffset.current = 0;
  }, [assistant.conversationId]);
  const reducedMotion = useReducedMotion();
  // Skill cards and runs (#2331): where they render, and their actions.
  const skillPlacement = useMemo(
    () => placeSkillRows(assistant.history, assistant.history?.messages ?? []),
    [assistant.history],
  );
  const skills = useAssistantSkillActions({
    conversationId: assistant.conversationId,
    scope: assistant.skillActionScope,
    apply: assistant.applySkillRecords,
    refresh: assistant.refreshHistory,
  });
  // Rows re-render when only a card, run or press changes.
  const skillRenderKey = useMemo(
    () => ({ placement: skillPlacement, press: skills.state }),
    [skillPlacement, skills.state],
  );
  const transcriptScroll = useTranscriptScrollFollow(
    transcript,
    assistant.conversationId,
    {
      reducedMotion,
      focused,
      loading: assistant.loading,
      historyError: !!assistant.error,
    },
  );
  const conversation = assistant.history?.conversation;
  const currentAgent = assistant.agent ?? conversation?.agent;
  const agentName = currentAgent
    ? chatAgentLabel(currentAgent)
    : assistant.agentId
      ? translateApp("Agent")
      : "NyxBot";
  // Specialists share this screen, so only NyxBot introduces itself as NyxBot.
  const isNyxBotChat = currentAgent
    ? currentAgent.kind === "nyxbot"
    : !assistant.agentId;
  const homeVisible = showNyxBotHome({
    home:
      (route?.params?.home === true && !route.params.draft) || !route?.params,
    contextual,
    nyxbot: isNyxBotChat,
    conversationId: assistant.conversationId,
    routeConversationId: route?.params?.conversationId,
    openLatest: route?.params?.openLatest,
    sending: assistant.sending,
    loading: assistant.loading,
    inputText: assistant.inputText,
    inputAttachments: assistant.inputAttachments,
  });
  const panelInsets = useSafeAreaInsets();
  const widePanel = quickRail && workspaceRightPanelLayout(
    windowWidth,
    chatColumn.maxWidth,
    panelInsets.left + panelInsets.right,
  ).enabled;
  const chatTitle = assistant.conversationId
    ? (conversation ? conversationTitle(conversation) : translateApp("Loading chat…"))
    : homeVisible
      ? translateApp("Home")
      : translateApp("New chat");

  const pendingCount =
    (assistant.history?.acknowledgements.filter((a) => a.status === "pending")
      .length ?? 0) + (assistant.history?.approvals.length ?? 0);
  const headerStatus = pendingCount
    ? ("Needs you" as const)
    : conversation?.active_turn || assistant.sending
      ? ("Running" as const)
      : undefined;
  const headerDetail = chatThreadInfo(
    assistant.conversationId
      ? (conversation ? conversationTitle(conversation) : undefined)
      : homeVisible
        ? translateApp("Home")
        : translateApp("New chat"),
    currentAgent?.name,
    assistant.conversationId ? conversation?.last_message_at : undefined,
  );
  const running = assistant.sending || !!conversation?.active_turn;
  const streamedText = assistant.live ? liveReplyText(assistant.live) : "";
  const liveText = sanitizeAssistantMessageContent(
    streamedText || conversation?.active_turn?.reply?.text || "",
  );
  const liveTextTurnId = streamedText ? assistant.live?.turnId : conversation?.active_turn?.turn_id;
  const liveAttachments = conversation?.active_turn?.attachments ?? [];
  const liveActivities = conversation?.active_turn?.activities ?? [];
  const destroyed = conversation?.agent?.destroyed;
  const streamPersisted =
    assistant.live?.turnId &&
    assistant.history?.messages.some(
      (message) =>
        message.turn_id === assistant.live?.turnId &&
        message.role === "assistant",
    );
  const optimisticUserPersisted =
    assistant.live?.turnId &&
    assistant.history?.messages.some(
      (message) =>
        message.turn_id === assistant.live?.turnId && message.role === "user",
    );
  const historyMessages = assistant.history?.messages;
  const nyxbot = useOwnNyxBotIdentity();
  // Decorative: the header's status text stays the source of truth.
  const mood = useAgentMood(
    assistant.conversationId,
    moodInputFor({
      activeTurn: conversation?.active_turn,
      sending: assistant.sending,
      liveText,
      pendingOwnerAction: pendingCount > 0,
    }),
    settledReplyOf(historyMessages),
  );
  const voiceEpoch = getAuthEpoch();
  const voiceSurfaceToken = useMemo(() => ({}), [voiceThread, voiceEpoch]);
  const currentVoiceSurface = useRef(voiceSurfaceToken);
  currentVoiceSurface.current = voiceSurfaceToken;
  const voiceSnapshot =
    voiceTranscript &&
    voiceTranscript.thread === assistant.conversationId &&
    voiceTranscript.epoch === voiceEpoch
      ? voiceTranscript.snapshot
      : undefined;
  // Caption IDs own voice messages. Microphone energy also includes noise and
  // playback, so it must not create a separate transcription placeholder.
  const messages = useMemo(
    () => groupVoiceMessages(
      mergeVoiceTranscript(historyMessages ?? [], voiceSnapshot),
    ),
    [historyMessages, voiceSnapshot],
  );
  const revealedMessage = useRef<string | undefined>(undefined);
  const messageTarget = route?.params?.messageId;
  const targetIndex = messageTarget ? voiceMessageIndex(messages, messageTarget) : -1;
  const revealMessage = () => {
    if (!focused || targetIndex < 0 || !messageTarget || !transcript.current) return;
    const key = `${assistant.conversationId}:${messageTarget}`;
    if (revealedMessage.current === key) return;
    transcriptScroll.pause();
    transcript.current.scrollToIndex({
      index: targetIndex,
      animated: false,
      viewPosition: 0.5,
    });
    revealedMessage.current = key;
  };
  useEffect(() => {
    if (!messageTarget) revealedMessage.current = undefined;
    revealMessage();
  });
  const voiceHistory = useRef(historyMessages);
  voiceHistory.current = historyMessages;
  const receiveVoiceSnapshot = useCallback(
    (snapshot: VoiceSnapshot | undefined) => {
      // Unmounting the controls must not erase captions before history catches up.
      if (
        !snapshot ||
        !voiceThread ||
        getAuthEpoch() !== voiceEpoch ||
        currentVoiceSurface.current !== voiceSurfaceToken
      )
        return;
      if (voiceContext.current.conversationId !== voiceThread) return;
      setVoiceTranscript((previous) => ({
        thread: voiceThread,
        epoch: voiceEpoch,
        snapshot: retainVoiceSnapshot(
          previous &&
            previous.thread === voiceThread &&
            previous.epoch === voiceEpoch
            ? previous.snapshot
            : undefined,
          snapshot,
          voiceHistory.current ?? [],
        ),
      }));
    },
    [voiceThread, voiceEpoch, voiceSurfaceToken],
  );
  const stableTranscript =
    messages.length > 0 &&
    !running &&
    !assistant.inputText &&
    !assistant.inputAttachments.length;
  const hasHistoryGap = (historyMessages ?? []).some(
    (item, index) =>
      index > 0 &&
      item.seq > (historyMessages?.[index - 1]?.seq ?? item.seq) + 1,
  );
  const canCompose =
    !running &&
    !destroyed &&
    !assistant.restricted &&
    assistant.online &&
    !assistant.loading &&
    !assistant.loadingOlder &&
    !assistant.recoveryRequired &&
    !route?.params?.openLatest &&
    assistant.agent?.can_use !== false &&
    (!!assistant.conversationId ||
      (assistant.agent?.can_use === true &&
        assistant.agent.status !== "destroyed"));
  const frameMetrics = useChatNativeFrames({
    focused: focused && !homeVisible && !voiceThread && transcriptScroll.ready,
    streaming: assistant.sending && !!assistant.live?.blocks?.length && !streamPersisted,
    scope: draftKey,
  });
  const uploads = useAssistantUploads({
    retainKey: draftKey,
    conversationId: assistant.conversationId,
    agentId: assistant.agentId,
    generation: composerGeneration,
    enabled: canCompose,
    online: assistant.online,
  });
  const guidance = useAssistantGuidance({
    scope: draftKey,
    conversationId: assistant.conversationId,
    turn: conversation?.active_turn,
    activeTurn: running,
    disabled:
      !assistant.online ||
      !!destroyed ||
      !!assistant.restricted ||
      assistant.loading ||
      assistant.recoveryRequired ||
      !!route?.params?.openLatest ||
      !!sheet ||
      openingVoice ||
      !!voiceThread,
    onRefresh: assistant.recover,
  });
  const connection = useComposerConnection(
    draftKey,
    !canCompose ||
      uploads.session.sending ||
      uploads.picking ||
      openingVoice ||
      !!voiceThread,
  );
  const newChatDisabled =
    assistant.loading ||
    !assistant.agentId ||
    ((assistant.sending || uploads.session.sending) &&
      !assistant.conversationId);
  const permissionsLocked = running || uploads.session.sending;
  const headerDisabled =
    assistant.loading ||
    ((assistant.sending || uploads.session.sending) &&
      !assistant.conversationId);
  const voiceFeatures = useQuery({
    queryKey: ["workspace", "voice-features", getAuthEpoch()],
    queryFn: ({ signal }) => assistantVoiceFeatures(signal),
    enabled: assistant.online,
    retry: false,
    staleTime: 30000,
  });
  const dictation = useComposerDictation({
    scope: `${assistant.agentId}:${assistant.conversationId ?? "new"}:${composerGeneration}`,
    enabled:
      canCompose &&
      !uploads.picking &&
      !uploads.session.sending &&
      !openingVoice &&
      !voiceThread &&
      // Apple's recognizer only fills the composer: no NyxID voice service,
      // feature flag or thread eligibility is involved.
      !destroyed,
    onInsert: (text) => updateDraft(appendDictation(draft, text)),
  });
  const canSend =
    canCompose &&
    !connection.unavailable &&
    !dictation.active &&
    !uploads.session.sending &&
    !uploads.blocked &&
    !uploads.picking &&
    (!!draft.trim() || uploads.files.length > 0) &&
    [...draft].length <= 32768;

  const canGuideSend =
    guidance.canSteer &&
    !guidance.submitting &&
    !dictation.active &&
    !uploads.files.length &&
    !uploads.picking &&
    !!draft.trim() &&
    [...draft].length <= guidance.maxChars;
  const trailingControl = composerTrailingControl({
    enabled:
      NATIVE_VOICE_ENTRY_ENABLED &&
      voiceFeatures.data?.includes("assistant:voice") === true,
    running,
    conversationId: assistant.conversationId,
    text: draft,
    attachmentCount: uploads.files.length,
    uploadBlocked:
      !!connection.connection ||
      uploads.blocked ||
      uploads.picking ||
      uploads.session.sending,
    recording: dictation.active,
    channel: conversation?.channel,
    destroyed: !!destroyed,
    canCompose,
    canSend,
    voiceOpen: !!voiceThread && voiceThread === assistant.conversationId,
    openingVoice,
    stopDisabled:
      stopProtected ||
      assistant.mutating ||
      conversation?.active_turn?.stop_requested,
  });
  const voiceAvailable = trailingControl.kind === "voice";
  const launchInputLayout = useLaunchInput(
    "chat_composer",
    focused && canCompose && (homeVisible || transcriptScroll.ready) && !sheet && !dictation.active &&
      !voiceThread && !openingVoice && !voicePreferencesOpen && !uploads.picking && !uploads.session.sending,
    draftKey,
  );
  const voiceContext = useRef({
    agentId: assistant.agentId,
    conversationId: assistant.conversationId,
    epoch: getAuthEpoch(),
    revision: draftRevision.current,
    voiceAllowed: canCompose && voiceAvailable,
    focused,
  });
  voiceContext.current = {
    agentId: assistant.agentId,
    conversationId: assistant.conversationId,
    epoch: getAuthEpoch(),
    revision: draftRevision.current,
    voiceAllowed: canCompose && voiceAvailable,
    focused,
  };
  useEffect(() => {
    setOpeningVoice(false);
    return () => {
      voiceOpening.current?.abort();
    };
  }, [
    route?.params?.agentId,
    route?.params?.conversationId,
    assistant.agentId,
    assistant.conversationId,
    voiceEpoch,
    focused,
  ]);
  useEffect(() => {
    if (voiceThread && voiceThread !== assistant.conversationId)
      setVoiceThread(undefined);
  }, [voiceThread, assistant.conversationId]);
  useEffect(() => {
    setVoicePreferencesOpen(false);
    setVoiceTranscript((previous) =>
      previous &&
      previous.thread === assistant.conversationId &&
      previous.epoch === voiceEpoch
        ? previous
        : undefined,
    );
  }, [assistant.conversationId, voiceEpoch]);

  async function openVoice() {
    if (!focused || !canCompose || !voiceAvailable || voiceOpening.current)
      return;
    if (voiceThread === assistant.conversationId && voiceThread) return;
    const scope = { ...voiceContext.current, revision: draftRevision.current };
    const controller = new AbortController();
    voiceOpening.current = controller;
    setOpeningVoice(true);
    setLocalError(undefined);
    const current = () =>
      !controller.signal.aborted &&
      voiceContext.current.agentId === scope.agentId &&
      voiceContext.current.conversationId === scope.conversationId &&
      voiceContext.current.voiceAllowed &&
      voiceContext.current.focused &&
      getAuthEpoch() === scope.epoch &&
      draftRevision.current === scope.revision;
    try {
      if (Keyboard.isVisible())
        await dismissKeyboardForVoice(controller.signal);
      else Keyboard.dismiss();
      if (!current()) return;
      const id =
        scope.conversationId ??
        (await uploads.session.ensureConversation(
          () => createVoiceDraft(scope.agentId, controller.signal),
        ));
      if (!current()) return;
      if (!scope.conversationId) {
        if (uploads.session.model) {
          await uploads.session.applyDraftModel(id, assistantApi.changeModel);
          if (!current()) return;
        }
        await uploads.session.consumeDraft();
        if (!current()) return;
        adoptedId.current = id;
        assistant.openConversation(id);
        navigation.setParams({
          conversationId: id,
          acknowledgementId: undefined,
          home: false,
          draft: false,
          draftId: undefined,
          openLatest: false,
        });
      }
      setVoiceThread(id);
    } catch (cause) {
      if (current())
        setLocalError(
          () => (translateApp(
            cause instanceof Error
              ? cause.message
              : translateApp("Voice could not open. Try again."),
          )),
        );
    } finally {
      if (voiceOpening.current === controller) {
        voiceOpening.current = undefined;
        if (!controller.signal.aborted) setOpeningVoice(false);
      }
    }
  }

  const openSafeLink = useCallback(
    (url: string): boolean => {
      const href = safeAssistantLinkUrl(url);
      if (!href) return false;
      if (linkHost?.(href)) return false;
      const automation = parseAutomationLink(href, getFrontendUrl());
      if (automation?.kind === "invalid") {
        Alert.alert(
          translateApp("Could not open automation"), automation.message);
      } else if (automation?.kind === "automation") {
        navigation.dispatch(
          workspaceNavigateAction("Automations", {
            agentId: undefined,
            ...automation.params,
          }),
        );
      } else {
        void WebBrowser.openBrowserAsync(href).catch(() => undefined);
      }
      return false;
    },
    [navigation, linkHost],
  );

  useEffect(() => {
    if (
      !route?.params?.openLatest ||
      route.params.conversationId ||
      !route.params.agentId ||
      assistant.indexedAgentId !== route.params.agentId
    )
      return;
    const id = assistant.conversations[0]?.id;
    navigation.setParams({
      conversationId: id,
      acknowledgementId: undefined,
      openLatest: false,
    });
    if (id) assistant.openConversation(id);
  }, [
    route?.params?.openLatest,
    route?.params?.conversationId,
    route?.params?.agentId,
    assistant.indexedAgentId,
    assistant.conversations,
    assistant.openConversation,
    navigation,
  ]);

  useLayoutEffect(() => {
    setLocalError(undefined);
  }, [assistant.conversationId]);
  useLayoutEffect(() => {
    // Persisting the first turn's identity is not a user switching chats.
    if (
      adoptedId.current &&
      route?.params?.conversationId === adoptedId.current
    ) {
      adoptedId.current = undefined;
      const value =
        assistantDraftStore.get<string>(`text:${draftOwner.current}`) ?? "";
      assistantDraftStore.delete(`text:${draftOwner.current}`);
      assistantDraftStore.set(`text:${draftKey}`, value);
      draftOwner.current = draftKey;
      return;
    }
    draftRevision.current += 1;
    draftOwner.current = draftKey;
    setDraft(assistantDraftStore.get<string>(`text:${draftKey}`) ?? "");
  }, [draftKey]);
  useEffect(() => {
    if (!stopProtected) return;
    const timeout = setTimeout(
      () => setStopProtected(false),
      ASSISTANT_SEND_PRESS_GRACE_MS,
    );
    return () => clearTimeout(timeout);
  }, [stopProtected]);

  async function perform(operation: () => Promise<unknown>) {
    setLocalError(undefined);
    try {
      await operation();
    } catch (cause) {
      setLocalError(
        () => (cause instanceof Error
          ? cause.message
          : translateApp("Could not complete this action.")),
      );
    }
  }

  function newChat() {
    setComposerGeneration((value) => value + 1);
    const agentId = assistant.agentId;
    assistant.openConversation();
    navigation.setParams(newAssistantChatParams(agentId));
    setSheet(undefined);
  }

  const pickerDestination = useRef<(() => void) | undefined>(undefined);
  const pickerScope = `${getAuthEpoch()}:${draftKey}`;
  useEffect(
    () => () => {
      pickerDestination.current = undefined;
    },
    [pickerScope],
  );
  function finishPickerDismissal() {
    const action = pickerDestination.current;
    pickerDestination.current = undefined;
    action?.();
  }
  useEffect(() => {
    // iOS reports native dismissal completion; Android Modal has no onDismiss.
    if (sheet || Platform.OS === "ios" || !pickerDestination.current) return;
    const timer = setTimeout(finishPickerDismissal, reducedMotion ? 0 : 350);
    return () => clearTimeout(timer);
  }, [sheet, reducedMotion]);
  function afterPickerDismissal(action: () => void) {
    if (pickerDestination.current) return;
    if (sheet !== "agents") {
      action();
      return;
    }
    const epoch = getAuthEpoch();
    pickerDestination.current = () => {
      if (getAuthEpoch() === epoch) action();
    };
    setSheet(undefined);
  }
  function openDetails() {
    afterPickerDismissal(() =>
      navigation.push("AssistantDetails", {
        agentId: currentAgent?.id ?? assistant.agentId,
        conversationId: assistant.conversationId,
        ...(!assistant.conversationId ? { draftKey, draftEpoch: getAuthEpoch() } : {}),
      }),
    );
  }

  const notificationRuntime = useNotificationRuntime();
  const bell = useNotificationIndicator(notificationRuntime.active);
  useVisibleThreadRead(
    assistant.conversationId
      ? { type: "conversation", id: assistant.conversationId }
      : undefined,
    bell.enabled,
    notificationRuntime.active,
  );
  function openNotifications() {
    afterPickerDismissal(() => navigation.push("Notifications"));
  }

  const hasVoicePreferences =
    !!voiceThread && voiceThread === assistant.conversationId;
  const voiceMenuSurface = hasVoicePreferences ? voiceSurfaceToken : undefined;
  function openVoicePreferences() {
    if (
      getAuthEpoch() === voiceEpoch &&
      currentVoiceSurface.current === voiceSurfaceToken &&
      voiceContext.current.focused &&
      voiceContext.current.conversationId === voiceThread
    ) {
      setVoicePreferencesOpen(true);
    }
  }
  function openSettings() {
    // The same Settings sheet the sidebar's Settings row opens.
    afterPickerDismissal(() =>
      navigation.dispatch(workspaceNavigateAction("AccountSettings")),
    );
  }

  const menuScope = JSON.stringify([
    pickerScope,
    assistant.agentId,
    assistant.conversationId,
    voiceThread,
    bell.enabled,
  ]);
  const headerHandlers = useRef({
    newChat,
    openDetails,
    openNotifications,
    openSettings,
    openVoicePreferences,
    menuScope,
    focused,
    headerDisabled,
  });
  headerHandlers.current = {
    newChat,
    openDetails,
    openNotifications,
    openSettings,
    openVoicePreferences,
    menuScope,
    focused,
    headerDisabled,
  };
  const headerOptions = useMemo<NativeStackNavigationOptions>(() => {
    function selectOption(
      option: "openDetails" | "openNotifications" | "openSettings" | "openVoicePreferences",
    ) {
      const current = headerHandlers.current;
      if (
        current.focused &&
        (option !== "openNotifications" || !current.headerDisabled) &&
        current.menuScope === menuScope &&
        getAuthEpoch() === voiceEpoch &&
        (!voiceMenuSurface || currentVoiceSurface.current === voiceMenuSurface)
      ) {
        current[option]();
      }
    }
    const actions = () => (
      <WorkspaceHeaderVisibility>
        <ChatHeaderActions
          newChatDisabled={newChatDisabled}
          menuDisabled={!focused}
          menuScope={menuScope}
          onNewChat={() => headerHandlers.current.newChat()}
          onDetails={() => selectOption("openDetails")}
          onSettings={() => selectOption("openSettings")}
          notifications={
            bell.enabled
              ? {
                  unread: bell.unread,
                  needsDecision: bell.needsDecision,
                  disabled: headerDisabled,
                  onPress: () => selectOption("openNotifications"),
                }
              : undefined
          }
          onVoicePreferences={
            voiceMenuSurface
              ? () => selectOption("openVoicePreferences")
              : undefined
          }
        />
      </WorkspaceHeaderVisibility>
    );
    return {
      header: ChatHeaderFrame,
      headerTitle: () => (
        <WorkspaceHeaderVisibility>
          <ChatIdentity
            compact={quickRail}
            floating
            name={agentName}
            detail={headerDetail}
            status={headerStatus}
            mood={mood}
            agent={
              currentAgent ?? {
                id: assistant.agentId ?? "nyxbot",
                name: agentName,
                kind: isNyxBotChat ? "nyxbot" : "specialist",
              }
            }
            disabled={headerDisabled}
            onPress={() => setSheet("agents")}
          />
        </WorkspaceHeaderVisibility>
      ),
      headerRight: actions,
      unstable_headerRightItems: () => [
        { type: "custom", element: actions(), hidesSharedBackground: true },
      ],
    };
  }, [
    agentName,
    headerDetail,
    headerStatus,
    mood,
    assistant.agentId,
    isNyxBotChat,
    currentAgent,
    chatTitle,
    conversation?.title,
    colors.textPrimary,
    colors.textSecondary,
    headerDisabled,
    newChatDisabled,
    bell.enabled,
    bell.unread,
    bell.needsDecision,
    quickRail,
    focused,
    menuScope,
    voiceEpoch,
    voiceMenuSurface,
    t,
  ]);

  useWorkspaceBack({
    // The primary Chats destination always keeps the drawer available. Only
    // contextual chats pushed from another screen have a native Back parent.
    active: false,
    defaultRole: contextual ? "back" : "menu",
    disabled:
      (assistant.sending || uploads.session.sending) &&
      !assistant.conversationId,
    options: headerOptions,
    onBack: () => navigation.goBack(),
  });
  // The Duo's chats have no top bar: the same controls (Menu or Back, the
  // agent's picker, More) sit in the status column in both modes.
  useWorkspaceColumnHeader({
    role: contextual ? "back" : "menu",
    onBack: () => navigation.goBack(),
    disabled: headerDisabled,
    identity: {
      label: t("{{name}}. Choose agent", { name: agentName }),
      agent: currentAgent ?? {
        id: assistant.agentId ?? "nyxbot",
        name: agentName,
        kind: isNyxBotChat ? "nyxbot" : "specialist",
      },
      disabled: headerDisabled,
      onPress: () => setSheet("agents"),
    },
    more: {
      label: t("Chat options"),
      onPress: () => headerHandlers.current.openDetails(),
    },
  });

  async function sendDraft() {
    if (!(canSend || canGuideSend) || !composerPress.current("send")) return;
    const epoch = running ? null : beginPerformanceSample();
    const sample = epoch === null
      ? undefined
      : new AssistantTurnPerformance(
          (timings) => submitPerformanceSample(epoch, "mobile.perf_chat_turn", timings),
          undefined,
          subscribePerformanceConsent,
        );
    if (!running) turnPerformance.current = sample;
    setStopProtected(true);
    transcriptScroll.follow();
    await perform(() =>
      submitAssistantDraft({
        draft,
        updateDraft,
        getRevision: () => draftRevision.current,
        send: async (text) => {
          if (running) return guidance.submit(text, uploads.files.length);
          try {
            const accepted = await uploads.session.submit(async (payload) => {
              const model = assistant.conversationId ? undefined : uploads.session.model;
              if (model && payload)
                await uploads.session.applyDraftModel(payload.conversationId, assistantApi.changeModel);
              return assistant.send(
                connection.prefix(text),
                undefined,
                payload,
                undefined,
                payload ? undefined : model,
                sample,
              );
            });
            if (accepted) connection.sent();
            else sample?.finish("error");
            return accepted;
          } catch (cause) {
            sample?.finish("error");
            throw cause;
          }
        },
      }),
    );
  }

  // Activity ids are unique, so one set serves every turn's disclosure.
  const confirmationActivityIds = new Set(
    (assistant.history?.acknowledgements ?? []).flatMap((row) =>
      row.activity_id ? [row.activity_id] : [],
    ),
  );

  function renderMessage({
    item,
    index,
  }: {
    item: GroupedVoiceMessage;
    index: number;
  }) {
    const isUser = item.role === "user";
    const voiceLabel = voiceTranscriptLabel(
      item,
      voiceThread ? voiceSnapshot : undefined,
    );
    const resetAt = Date.parse(conversation?.context_reset_at ?? "");
    const resetHere =
      Number.isFinite(resetAt) &&
      Date.parse(item.created_at) > resetAt &&
      (index === 0 || Date.parse(messages[index - 1]!.created_at) <= resetAt);
    if (item.continuation_of)
      return (
        <Label muted accessibilityLiveRegion="polite" style={styles.message}>
          {translateApp("Continuing after your decision")}
        </Label>
      );
    if (item.role === "event" || item.role === "orchestrator")
      return (
        <AssistantSystemMessage
          message={item}
          skillLines={
            item.skill_actions?.length
              ? skillActionLines(assistant.history, item).map((line) =>
                  skillActionText(t, line),
                )
              : undefined
          }
          nyxbot={nyxbot}
          conversationId={assistant.conversationId}
          onOpenAutomations={() =>
            navigation.dispatch(workspaceNavigateAction("Automations"))
          }
        />
      );
    const input = retryInput(assistant.history, item);
    const attribution = [
      isUser
        ? ""
        : item.role === "assistant"
          ? (conversation?.agent?.display_name ??
            conversation?.agent?.name ??
            "NyxBot")
          : translateApp("Update"),
      item.via,
    ]
      .filter(Boolean)
      .join(" · ");
    // Notes about the transcript itself, never inside anyone's bubble.
    const notes = (
      <>
        {index > 0 &&
        !item.voiceTransient &&
        !messages[index - 1]?.voiceTransient &&
        item.seq >
          (messages[index - 1]?.voiceGroup?.at(-1)?.seq ??
            messages[index - 1]?.seq ??
            item.seq) + 1 ? (
          <Notice
            message={translateApp(
              "Messages between these pages haven't loaded yet. Load missing messages to restore them.",
            )}
          />
        ) : null}
        {resetHere ? (
          <Label muted accessibilityLabel={translateApp("Conversation context reset")}
          >
            {contextResetCopy(conversation?.context_reset_reason)}
          </Label>
        ) : null}
      </>
    );
    const body = (
      <>
        {attribution ? (
          <Label
            muted
            style={[
              styles.messageLabel,
              isUser && { color: bubble.foreground },
            ]}
          >
            {attribution}
          </Label>
        ) : null}
        {isUser && item.steering ? (
          <Label style={{ color: bubble.foreground }}>{translateApp("Steering · {{code}}", { code: steeringNotice(item.steering.code, item.steering.outcome) })}
          </Label>
        ) : null}
        {item.continued_after_restart && <Label muted>{translateApp("Continued after a restart.")}</Label>}
        {isUser ? (
          item.text || voiceLabel ? (
            <Text
              selectable
              style={[styles.messageText, { color: bubble.foreground }]}
            >
              {item.text || translateApp("Transcribing…")}
            </Text>
          ) : null
        ) : (
          <AssistantReplyBody
            text={sanitizeAssistantMessageContent(item.text)}
            onTextCommit={
              focused && item.role === "assistant"
                ? turnPerformance.current?.commitFor(item.turn_id)
                : undefined
            }
            onLinkPress={openSafeLink}
            activity={
              item.activities.length ||
              (item.turn_metadata?.capacity_wait_ms ?? 0) > 0 ||
              (item.turn_metadata?.attempts ?? 0) > 1 ||
              item.turn_metadata?.channel_delivery ||
              assistant.history?.acknowledgements.some(
                (row) =>
                  row.status !== "pending" &&
                  !row.authored_skill &&
                  row.creation_turn_id === item.turn_id,
              ) ||
              assistant.history?.cma_operations?.some(
                (row) => row.turn_id === item.turn_id,
              ) ? (
                <>
                  <AssistantActivityDisclosure
                    key={item.id}
                    activities={item.activities}
                    activityTotal={item.activity_total}
                    turnLabel={
                      item.error_code === "cancelled"
                        ? translateApp("Stopped")
                        : item.status === "failed"
                          ? translateApp("Turn failed")
                          : item.status === "completed" ? translateApp("Completed")
                            : translateApp("Status unavailable")
                    }
                    turnFailed={
                      item.status === "failed" &&
                      item.error_code !== "cancelled"
                    }
                    metadata={item.turn_metadata}
                    confirmationActivityIds={confirmationActivityIds}
                    decisions={(
                      assistant.history?.acknowledgements ?? []
                    ).filter(
                      (row) =>
                        row.status !== "pending" &&
                        !row.authored_skill &&
                        row.creation_turn_id === item.turn_id,
                    )}
                    onToggle={() => {
                      // Opening details is an explicit reading action. Keep the header
                      // in view instead of following the newly expanded list to its end.
                      transcriptScroll.pause();
                    }}
                  />
                  {conversation?.id &&
                    item.activities
                      .filter((activity) => activity.machine)
                      .map((activity) => (
                        <MachineToolCard
                          key={`machine:${activity.id}`}
                          receipt={activity.machine!}
                          decision={activity.decision}
                          attachments={item.attachments}
                          conversationId={conversation.id}
                          onOpenDesktop={(params) =>
                            navigation.navigate("MachineDesktop", params)
                          }
                        />
                      ))}
                  {!isUser &&
                    assistant.history?.cma_operations
                      ?.filter(
                        (operation) => operation.turn_id === item.turn_id,
                      )
                      .map((operation) => (
                        <AssistantCmaOperation
                          key={operation.id}
                          operation={operation}
                        />
                      ))}
                </>
              ) : undefined
            }
          />
        )}
        {voiceLabel && item.text ? (
          <Label
            muted
            style={[
              styles.messageLabel,
              isUser && { color: bubble.foreground, opacity: 0.7 },
            ]}
          >
            {voiceLabel}
          </Label>
        ) : null}
        {item.attachments
          .filter(
            (attachment) =>
              !item.activities.some(
                (a) => a.machine?.screenshot_id === attachment.id,
              ),
          )
          .map((attachment) => (
            <AssistantAttachmentView
              key={attachment.id}
              attachment={attachment}
              conversationId={assistant.conversationId}
              captionColor={isUser ? bubble.foreground : undefined}
            />
          ))}
        {!isUser ? (
          <AssistantMessageNotices
            message={item}
            onOpenBilling={() =>
              navigation.dispatch(openWorkspaceSheetAction("UsageCredits"))
            }
          />
        ) : null}
        {input !== undefined ||
        (item.status === "failed" && item.error_code !== "cancelled") ? (
          <View style={styles.turnActions}>
            {input !== undefined ? (
              <QuietButton
                label={translateApp("Retry")}
                icon={<RotateCcw size={14} color={colors.textPrimary} />}
                disabled={
                  running ||
                  !assistant.online ||
                  assistant.recoveryRequired ||
                  assistant.loadingOlder
                }
                onPress={() => void perform(() => assistant.retry(item.id))}
              />
            ) : null}
            {item.status === "failed" && item.error_code !== "cancelled" ? (
              <QuietButton
                label={translateApp("Check retry availability")}
                disabled={
                  running || !assistant.online || assistant.loadingOlder
                }
                onPress={() =>
                  void perform(() => assistant.checkRecovery(item.id))
                }
              />
            ) : null}
          </View>
        ) : null}
      </>
    );
    // Your own messages: the bubble holds only what you sent; the time and
    // copy control sit under it in the page's quiet colour.
    const continuingVoice =
      item.voice &&
      !item.voice.complete &&
      !item.voice.interrupted &&
      voiceSnapshot?.session.id === item.voice.session_id &&
      voiceSnapshot.session.state !== "closed" &&
      voiceSnapshot.session.state !== "failed" &&
      !voiceSnapshot.session.end_requested;
    const footer =
      !item.voiceTransient &&
      item.voice?.sealed !== false &&
      !continuingVoice ? (
        <AssistantMessageFooter
          key={`${assistant.conversationId}:${item.anchorId ?? item.id}`}
          text={isUser ? item.text : sanitizeAssistantMessageContent(item.text)}
          timestamp={item.created_at}
          user={isUser}
          report={
            item.role === "assistant" &&
            item.status === "completed" &&
            assistant.conversationId
              ? {
                  kind: "conversation",
                  id: assistant.conversationId,
                  messageId: item.anchorId ?? item.id,
                  reported: isReported(item.feedback),
                }
              : undefined
          }
        />
      ) : null;
    const turn = (
      <ChatMessageTurn user={isUser} notes={notes} footer={footer}>
        {body}
      </ChatMessageTurn>
    );
    const skillBlock = isUser
      ? null
      : renderSkillBlock(skillPlacement.byReply.get(item.id));
    return skillBlock ? (
      <View style={styles.skillTurn}>
        {turn}
        {skillBlock}
      </View>
    ) : (
      turn
    );
  }

  /** A waiting skill step points at its action card, or the approvals below. */
  function showSkillWait(kind: "acknowledgement" | "approval", id: string) {
    if (kind === "acknowledgement" && assistant.conversationId) {
      assistant.openConversation(assistant.conversationId, id);
      navigation.setParams({ acknowledgementId: id, openLatest: false });
      return;
    }
    transcriptScroll.pause();
    transcript.current?.scrollToEnd({ animated: !reducedMotion });
  }

  function renderSkillBlock(block: SkillBlock | undefined) {
    if (!block || (!block.proposals.length && !block.runs.length)) return null;
    const offline = !assistant.online;
    return (
      <View style={styles.skillBlock}>
        {block.proposals.map((cards) => (
          <AssistantSkillProposal
            key={cards[0]!.proposal_id}
            cards={cards}
            press={skills.state}
            disabled={offline}
            onAction={(card, action) => void skills.cardAction(card, action)}
          />
        ))}
        {block.runs.map((run) => (
          <AssistantSkillRun
            key={run.id}
            run={run}
            busy={skills.state.busyId === run.id}
            disabled={
              offline || (!!skills.state.busyId && skills.state.busyId !== run.id)
            }
            notice={skills.state.notices[run.id]}
            error={skills.state.errors[run.id]}
            onAction={(action) => void skills.runAction(run, action)}
            onShowWait={showSkillWait}
          />
        ))}
      </View>
    );
  }

  function renderAuthoredReview(row: AssistantAcknowledgement) {
    return (
      <NativeAuthoredSkillReview
        acknowledgement={row}
        initiallyOpen={row.id === route?.params?.acknowledgementId}
        conversationId={assistant.conversationId!}
      />
    );
  }

  function renderAcknowledgement(row: AssistantAcknowledgement) {
    if (row.status !== "pending" || (assistant.agent?.owner_kind === "org" && assistant.agent.can_maintain === false && row.kind !== "action")) return null;
    return (
      <AssistantAcknowledgementCard
        key={row.id}
        row={row}
        selected={row.id === route?.params?.acknowledgementId}
        disabled={
          !!assistant.deciding || !assistant.online || assistant.loadingOlder
        }
        deciding={assistant.deciding === row.id}
        onDecision={(choice) =>
          void perform(() => assistant.decide(row.id, choice))
        }
        authoredReview={
          row.authored_skill ? renderAuthoredReview(row) : undefined
        }
      />
    );
  }

  const revealConfirmation: RevealReviewTarget = (target, heading, current) => {
    const viewport = transcriptViewport.current;
    if (!viewport) return;
    revealAssistantReviewTarget({
      viewport,
      target,
      current,
      offset: () => transcriptOffset.current,
      pause: transcriptScroll.pause,
      scroll: (offset) =>
        transcript.current?.scrollToOffset({ offset, animated: false }),
      focus: () => {
        const handle = findNodeHandle(heading);
        if (handle) AccessibilityInfo.setAccessibilityFocus(handle);
      },
    });
  };

  const openPanelConversation = assistant.openConversation;
  const openPanelChat = useCallback(
    (agentId: string, conversationId?: string, acknowledgementId?: string) => {
                if (newChatDisabled || running || uploads.session.sending)
                  return;
                setComposerGeneration((value) => value + 1);
                openPanelConversation(conversationId, acknowledgementId);
                navigation.setParams({
                  agentId,
                  conversationId,
                  acknowledgementId,
                  home: false,
                  draft: false,
                  openLatest: !conversationId,
                });
              },
    [newChatDisabled, running, uploads.session.sending, openPanelConversation, navigation],
  );
  const createPanelAgent = useCallback(
    () => navigation.dispatch(openWorkspacePageAction("AgentCreate")),
    [navigation],
  );
  const rightPanel = useMemo(() => (
    <AssistantRightPanel
      home={homeVisible}
      agent={currentAgent ?? undefined}
      conversation={conversation}
      onChat={openPanelChat}
      onNewAgent={createPanelAgent}
    />
  ), [homeVisible, currentAgent, conversation, openPanelChat, createPanelAgent]);

  if (assistant.restricted) return (
    <WorkspacePage title={translateApp("Chat access is restricted.")}>
      <ActionButton label={translateApp("Back to workspace")} onPress={() => navigation.setParams({
        conversationId: undefined, agentId: undefined, acknowledgementId: undefined,
        messageId: undefined, openLatest: false, draft: false, home: true,
      })} />
    </WorkspacePage>
  );
  return (
    <WorkspacePage
      title={chatTitle}
      showHeading={false}
      scroll={false}
      contentStyle={styles.chatPage}
    >
      <RightPanelProvider enabled={widePanel}>
        <View style={styles.assistantColumns}>
          <View style={styles.assistantMain}
    >
      <AssistantConnectionBanner
        inset
        onRetry={() => void assistant.recover()}
      />
      {homeVisible && uploads.otherDraft ? (
        <View style={styles.errorRow}>
          <ActionButton
            label={t("Reopen draft chat")}
            variant="secondary"
            onPress={() => {
              const target = uploads.otherDraft;
              if (target?.name === "GroupChat")
                navigation.push("GroupChat", target.params);
              else if (target?.name === "Assistant")
                navigation.push("Assistant", target.params);
            }}
          />
          <ActionButton
            label={t("Discard chat draft")}
            variant="secondary"
            onPress={() =>
              Alert.alert(t("Discard chat draft?"), undefined, [
                { text: t("Cancel"), style: "cancel" },
                {
                  text: t("Discard"),
                  style: "destructive",
                  onPress: () => void uploads.discardOtherDraft(),
                },
              ])
            }
          />
        </View>
      ) : null}
      {assistant.agentsError ? (
        <View style={styles.errorRow}>
          <Notice message={assistant.agentsError} tone="error" />
          <ActionButton
            label={translateApp("Reload agents")}
                  variant="secondary"
            onPress={() => void assistant.reloadAgents()}
          />
        </View>
      ) : null}
      {assistant.error || localError ? (
        <View style={styles.errorRow}>
          <AssistantErrorNotice message={localError ?? assistant.error} />
          <ActionButton
            label={translateApp("Refresh history")}
                  variant="secondary"
            onPress={() => void assistant.recover()}
          />
        </View>
      ) : null}
      {destroyed ? (
        <View style={styles.errorRow}>
          <Notice message={translateApp(
                    "This agent was destroyed. This chat is read-only.",
                  )}
                />
        </View>
      ) : null}
      {route?.params?.openLatest ? (
        <View style={styles.errorRow}>
          <Notice message={translateApp("Opening {{name}}'s latest chat…", {
                    name: agentName,
                  })} />
        </View>
      ) : null}
      <TranscriptViewport
        key="transcript-column"
        ready={homeVisible || transcriptScroll.ready}
        viewportRef={transcriptViewport}
      >
        {homeVisible ? (
          <NyxBotHome
            key={getAuthEpoch()}
                  widePanel={widePanel}
                  scrollProps={{
              style: styles.fill,
              contentContainerStyle: [
                      transcriptColumnStyle(chatColumn.maxWidth),
                    ],
              scrollEventThrottle: 32,
              onLayout: (event) =>
                transcriptEdges.layout(event.nativeEvent.layout.height),
              onContentSizeChange: (_width, height) =>
                transcriptEdges.content(height),
              onScroll: (event) =>
                transcriptEdges.scroll(event.nativeEvent.contentOffset.y),
            }}
            onChat={(agentId, conversationId, acknowledgementId) => {
              if (newChatDisabled || running || uploads.session.sending) return;
              const agent = assistant.agents.find((row) => row.id === agentId);
              if (
                !agent ||
                agent.can_use === false ||
                agent.status === "destroyed"
              )
                return;
              setComposerGeneration((value) => value + 1);
              assistant.openConversation(conversationId, acknowledgementId);
              navigation.setParams({
                ...(conversationId
                  ? { home: false, draftId: undefined }
                  : newAssistantChatParams(agentId)),
                agentId,
                conversationId,
                acknowledgementId,
                draft: false,
                openLatest: !conversationId,
              });
            }}
            onStartNextStep={(step) => {
              if (newChatDisabled || running || uploads.session.sending) {
                setLocalError(
                        () => (translateApp(
                          "NyxBot is busy. Start this step once it finishes.",
                        )),
                      );
                return;
              }
              void perform(() => assistant.send(step.prompt));
            }}
            onOpenCrew={(groupId) =>
              navigation.navigate("GroupChat", { groupId })
            }
            onNewAgent={() =>
              navigation.dispatch(openWorkspacePageAction("AgentCreate"))
            }
            onNewCrew={() =>
              navigation.dispatch(openWorkspacePageAction("GroupEditor"))
            }
          />
        ) : (
          <FlatList
            // A live text-size change remounts the transcript: RN otherwise keeps
            // stale paragraph metrics and clips message, date and Markdown text.
            key={quickRail ? transcriptListKey(assistant.conversationId, fontScale) : assistant.conversationId ?? "new-chat"}
            ref={transcript}
            style={styles.fill}
            data={messages}
            extraData={skillRenderKey}
            keyExtractor={(item) => item.id}
            renderItem={renderMessage}
            ItemSeparatorComponent={ChatTranscriptSeparator}
            keyboardShouldPersistTaps="handled"
            keyboardDismissMode="on-drag"
            contentContainerStyle={[
              styles.transcript,
              transcriptColumnStyle(chatColumn.maxWidth),
            ]}
            // Anchor stable history only while reading it. Native row anchoring
            // competes with keeping the newest live or newly saved reply visible.
            maintainVisibleContentPosition={
              stableTranscript && !transcriptScroll.following
                ? { minIndexForVisible: 0 }
                : undefined
            }
            {...transcriptScroll.listProps}
            onScrollBeginDrag={() => {
              transcriptScroll.listProps.onScrollBeginDrag();
              frameMetrics.beginDrag();
            }}
            onScrollEndDrag={(event) => {
              transcriptScroll.listProps.onScrollEndDrag(event);
              frameMetrics.endDrag();
            }}
            onMomentumScrollBegin={() => {
              transcriptScroll.listProps.onMomentumScrollBegin();
              frameMetrics.momentumBegin();
            }}
            onMomentumScrollEnd={(event) => {
              transcriptScroll.listProps.onMomentumScrollEnd(event);
              frameMetrics.momentumEnd();
            }}
            onLayout={(event) => {
              transcriptScroll.listProps.onLayout(event);
              transcriptEdges.layout(event.nativeEvent.layout.height);
              revealMessage();
            }}
            onContentSizeChange={(width, height) => {
              transcriptScroll.listProps.onContentSizeChange(width, height);
              transcriptEdges.content(height);
              revealMessage();
            }}
            onScrollToIndexFailed={({ index, averageItemLength }) => {
              revealedMessage.current = undefined;
              transcript.current?.scrollToOffset({
                offset: index * averageItemLength,
                animated: false,
              });
            }}
            onScroll={(event) => {
              transcriptOffset.current = event.nativeEvent.contentOffset.y;
              transcriptScroll.listProps.onScroll(event);
              transcriptEdges.scroll(event.nativeEvent.contentOffset.y);
            }}
            ListHeaderComponent={
              assistant.history?.before_seq ? (
                <ActionButton
                  label={
                    hasHistoryGap
                      ? translateApp("Load missing messages")
                            : translateApp("Load earlier messages")
                        }
                  variant="secondary"
                  loading={assistant.loadingOlder}
                  // Page a stable transcript so dynamic footer changes cannot
                  // interfere with the native reading anchor.
                  disabled={
                    running ||
                    assistant.loading ||
                    !assistant.online ||
                    !!assistant.deciding ||
                    assistant.mutating
                  }
                  onPress={() => {
                    transcriptScroll.pause();
                    void assistant.loadOlder();
                  }}
                />
              ) : null
            }
            ListHeaderComponentStyle={styles.transcriptHeader}
            ListEmptyComponent={
              assistant.loading ? (
                <SkeletonRows
                  rows={4}
                  icon={false}
                  accessibilityLabel={translateApp("Loading messages")}
                      />
              ) : !assistant.sending && !voiceThread ? (
                <View style={styles.welcome}>
                  <Text
                    style={[styles.welcomeTitle, { color: colors.textPrimary }]}
                  >
                    {isNyxBotChat ? translateApp("Hi, I'm NyxBot.")
                            : translateApp("How can I help?")}
                  </Text>
                  {isNyxBotChat ? (
                    <Text
                      style={[
                        styles.welcomeBody,
                        { color: colors.textSecondary },
                      ]}
                    >
                            {translateApp(
                              "I'm here to help you use NyxID, manage your NyxID services and automate them.",
                            )}
                          </Text>
                  ) : null}
                </View>
              ) : null
            }
            ListFooterComponent={
              <View style={styles.footer}>
                {conversation?.context_reset_at &&
                (!messages.length ||
                  Date.parse(messages.at(-1)!.created_at) <=
                    Date.parse(conversation.context_reset_at)) ? (
                  <Label muted accessibilityLabel={translateApp(
                            "Conversation context reset",
                          )}
                        >
                    {contextResetCopy(conversation.context_reset_reason)}
                  </Label>
                ) : null}
                {(assistant.inputText ||
                  assistant.inputAttachments.length > 0) &&
                !optimisticUserPersisted ? (
                  <View
                    style={[
                      styles.message,
                      styles.userRow,
                      styles.userMessage,
                      {
                        backgroundColor: bubble.background,
                      },
                    ]}
                  >
                    <Label
                      style={[
                        styles.messageLabel,
                        { color: bubble.foreground },
                      ]}
                    >
                            {translateApp("Sending…")}
                          </Label>
                    {assistant.inputText ? (
                      <Text
                        selectable
                        style={[
                          styles.messageText,
                          { color: bubble.foreground },
                        ]}
                      >
                        {assistant.inputText}
                      </Text>
                    ) : null}
                    {assistant.inputAttachments.map((attachment) => (
                      <AssistantAttachmentView
                        key={attachment.id}
                        attachment={attachment}
                        captionColor={bubble.foreground}
                        conversationId={
                          assistant.conversationId ??
                          assistant.live?.conversationId
                        }
                      />
                    ))}
                  </View>
                ) : null}
                {running && !streamPersisted ? (
                  <View style={styles.message}>
                    {conversation?.active_turn?.continued_after_restart && <Label muted>{translateApp("Continued after a restart.")}</Label>}
                    <Label muted style={styles.messageLabel}>
                      {agentName}
                    </Label>
                    <AssistantReplyBody
                      text={liveText}
                      onTextCommit={focused ? turnPerformance.current?.commitFor(liveTextTurnId) : undefined}
                      onLinkPress={openSafeLink}
                      activity={
                        liveActivities.length ? (
                          <>
                            <AssistantActivityDisclosure
                              key={
                                conversation?.active_turn?.turn_id ??
                                assistant.live?.turnId ??
                                "pending-turn"
                              }
                              activities={liveActivities}
                              activityTotal={
                                conversation?.active_turn?.activity_total
                              }
                              turnLabel={translateApp("Working…")}
                                    confirmationActivityIds={confirmationActivityIds}
                              onToggle={() => {
                                transcriptScroll.pause();
                              }}
                            />
                            {conversation?.id &&
                              liveActivities
                                .filter((activity) => activity.machine)
                                .map((activity) => (
                                  <MachineToolCard
                                    key={`machine:${activity.id}`}
                                    receipt={activity.machine!}
                          decision={activity.decision}
                                    attachments={liveAttachments}
                                    conversationId={conversation.id}
                                    onOpenDesktop={(params) =>
                                      navigation.navigate(
                                        "MachineDesktop",
                                        params,
                                      )
                                    }
                                  />
                                ))}
                          </>
                        ) : undefined
                      }
                    />
                    {liveAttachments
                      .filter(
                        (a) =>
                          !liveActivities.some(
                            (tool) => tool.machine?.screenshot_id === a.id,
                          ),
                      )
                      .map((a) => (
                        <AssistantAttachmentView
                          key={a.id}
                          attachment={a}
                          conversationId={
                            assistant.conversationId ??
                            assistant.live?.conversationId
                          }
                        />
                      ))}
                    <AssistantTurnStatus
                      turn={conversation?.active_turn}
                      live={assistant.live}
                      pendingApproval={
                        !!assistant.history?.approvals.length ||
                        !!assistant.history?.acknowledgements.some(
                          (row) => row.status === "pending",
                        )
                      }
                      interrupted={assistant.interrupted}
                    />
                    {assistant.history?.cma_operations
                      ?.filter(
                        (operation) =>
                          operation.turn_id ===
                          (conversation?.active_turn?.turn_id ??
                            assistant.live?.turnId),
                      )
                      .map((operation) => (
                        <AssistantCmaOperation
                          key={operation.id}
                          operation={operation}
                        />
                      ))}
                  </View>
                ) : null}
                {renderSkillBlock(skillPlacement.tail)}
                <AssistantWaitingNote
                  items={assistant.history?.waiting ?? []}
                  agentName={agentName}
                  pendingEvents={conversation?.pending_events}
                />
                <AssistantAcknowledgements
                  key={conversation?.id ?? "draft"}
                  acknowledgements={(
                    assistant.history?.acknowledgements ?? []
                  ).filter(
                    (row) =>
                      row.status === "pending" ||
                      row.authored_skill ||
                      row.id === route?.params?.acknowledgementId ||
                      !messages.some(
                        (message) =>
                          message.role === "assistant" &&
                          message.turn_id === row.creation_turn_id,
                      ),
                  )}
                  selectedId={route?.params?.acknowledgementId}
                  scope={`${getAuthEpoch()}:${conversation?.id ?? "draft"}`}
                  active={assistant.active && !sheet}
                  onReveal={revealConfirmation}
                  onOpenLink={openSafeLink}
                  renderPending={renderAcknowledgement}
                  renderAuthoredReview={renderAuthoredReview}
                  onToggle={() => transcriptScroll.pause()}
                />
                {assistant.history?.approvals.map((approval) => (
                  <AssistantApprovalCard
                    key={approval.id}
                    approval={approval}
                    disabled={
                      !assistant.active || !!assistant.deciding || !!destroyed
                    }
                    onDecide={(approved) =>
                      assistant.decideApproval(approval.id, approved)
                    }
                  />
                ))}
              </View>
            }
            {...railIndicator}
          />
        )}
        <JumpToLatest
          visible={!homeVisible && transcriptScroll.showJump}
          onPress={transcriptScroll.follow}
        />
        <ScrollEdgeFades edges={transcriptEdges.edges} color={colors.bg} />
      </TranscriptViewport>
      <ChatComposerDock>
        {/* Voice mode slides up in place of the composer; the chat above stays
            on screen, so its cards and links work during the call. */}
        {voiceThread && voiceThread === assistant.conversationId ? (
          <AssistantVoiceConversation
            key={`voice:${voiceThread}`}
            thread={voiceThread}
            agentName={agentName}
            agent={currentAgent??undefined}
            onClose={() => {
              if (
                getAuthEpoch() !== voiceEpoch ||
                currentVoiceSurface.current !== voiceSurfaceToken
              )
                return;
              setVoiceThread(undefined);
              setVoicePreferencesOpen(false);
            }}
            onSnapshot={receiveVoiceSnapshot}
            // The status column's More opens Details directly, so the call
            // exposes preferences in its own controls in that layout.
            preferencesOpen={columnHeader ? undefined : voicePreferencesOpen}
            onPreferencesClose={() => setVoicePreferencesOpen(false)}
            onUpdate={() => void assistant.recover()}
            onReview={(acknowledgementId) => {
              assistant.openConversation(voiceThread, acknowledgementId);
              navigation.setParams({
                conversationId: voiceThread,
                acknowledgementId,
                openLatest: false,
              });
            }}
          />
        ) : (
          <ComposerDictationFrame dictation={dictation}>
            {guidance.canSteer ? (
              <Label muted style={styles.composerHint}>
                      {translateApp(
                        "Still replying. What you send now steers this reply; Stop ends it.",
                      )}
                    </Label>
            ) : null}
            {guidance.notice ? (
              <View style={{ gap: 4, paddingHorizontal: 8 }}>
                <Label
                  muted
                  accessibilityLiveRegion="polite"
                  style={{ fontSize: 12 }}
                >
                  {steeringNotice(
                    guidance.notice.code,
                    guidance.notice.outcome,
                  )}
                </Label>
                {guidance.notice.code === "no_active_turn" &&
                guidance.notice.text ? (
                  <ActionButton
                    label={translateApp("Send as new message")}
                          compact
                    variant="secondary"
                    disabled={running || guidance.submitting || !canCompose}
                    onPress={() =>
                      void guidance.sendAsMessage((text) =>
                        assistant.send(text),
                      )
                    }
                  />
                ) : null}
              </View>
            ) : null}
            <ComposerConnectionPicker state={connection} />
            <AssistantPendingUploads
              files={uploads.files}
              reselect={uploads.session.reselect}
              retryDiscard={uploads.session.discardPending ? uploads.retryDiscard : undefined}
              choose={() => void uploads.pick("files")}
              dismiss={() => uploads.session.dismissReselection()}
              resume={() => uploads.session.resume()}
              canResume={
                canCompose && !uploads.picking && !uploads.session.sending
              }
              remove={uploads.remove}
              disabled={running || uploads.session.sending}
              showMentionHandles={false}
            />
            {uploads.error || uploads.notice ? (
              <Label
                style={{
                  color: uploads.error ? colors.danger : colors.textSecondary,
                }}
              >
                {uploads.error ?? uploads.notice}
              </Label>
            ) : null}
            <ChatComposerInput
              onInputLayout={launchInputLayout}
              dictation={dictation}
              value={draft}
              onChangeText={updateDraft}
              generation={`${draftKey}:${composerGeneration}`}
              editable={
                !destroyed &&
                !assistant.recoveryRequired &&
                !route?.params?.openLatest &&
                (!running || guidance.canSteer)
              }
              accessibilityLabel={translateApp("Message to assistant")}
                    placeholder={
                guidance.canSteer
                  ? translateApp("Guide this running reply…")
                        : translateApp("Message {{name}}", {
                            name: agentName,
                          })
                    }
              compactWhenIdle={!dictation.active}
              renderActions={(mentionAction, layout) => (
                <ChatComposerToolbar
                  layout={layout}
                  dictation={dictation}
                  dictationDisabled={
                    !canCompose ||
                    uploads.picking ||
                    uploads.session.sending ||
                    openingVoice ||
                    !!voiceThread
                  }
                  attach={{
                    label: translateApp(
                            "Attach photos or files, or take a photo",
                          ),
                    busy: uploads.picking,
                    disabled:
                      !canCompose ||
                      dictation.active ||
                      uploads.picking ||
                      uploads.session.sending ||
                      uploads.files.length >= 10,
                    onPress: () =>
                      uploads.choose([
                        {
                          label: translateApp("Use a connection"),
                          onPress: connection.choose,
                        },
                      ]),
                  }}
                  mention={mentionAction}
                  settings={
                    <AssistantComposerSettings
                      hideTrigger={layout.compact}
                      scope={`${getAuthEpoch()}:${draftKey}`}
                      agentOverride={assistant.agent?.access_mode_override}
                      activeTurn={permissionsLocked}
                      disabled={
                        !assistant.online ||
                        !assistant.agent ||
                        !!destroyed ||
                        assistant.loading ||
                        assistant.recoveryRequired ||
                        uploads.picking ||
                        openingVoice ||
                        !!voiceThread
                      }
                      visible={sheet === "permissions"}
                      onOpenChange={(open) =>
                        setSheet(open ? "permissions" : undefined)
                      }
                    />
                  }
                >
                  {guidance.canSteer && draft.trim() ? (
                    <ActionButton
                      label={translateApp("Steer")}
                            accessibilityLabel={translateApp("Send guidance")}
                            compact
                      disabled={!canGuideSend}
                      loading={guidance.submitting}
                      onPress={() => void sendDraft()}
                    />
                  ) : null}
                  <ComposerSubmitButton
                    {...trailingControl}
                    label={
                      trailingControl.kind === "stop"
                        ? translateApp("Stop assistant")
                              : trailingControl.kind === "voice"
                          ? translateApp("Open voice call")
                                : translateApp("Send message")
                          }
                    onPress={() => {
                      if (trailingControl.kind === "stop") {
                        if (composerPress.current("stop")) void assistant.stop();
                      } else if (trailingControl.kind === "voice") {
                        void openVoice();
                      } else {
                        void sendDraft();
                      }
                    }}
                  />
                </ChatComposerToolbar>
              )}
            />
            {assistant.recoveryRequired || uploads.blocked ? (
              <Label muted style={styles.composerHint}>
                {assistant.recoveryRequired
                  ? translateApp("Open the saved chat before continuing.")
                        : translateApp(
                            "Wait for uploads or remove failed files.",
                          )}
              </Label>
            ) : null}
            {[...draft].length >
            (guidance.canSteer ? guidance.maxChars : 32768) ? (
              <Label style={{ color: colors.danger }}>
                {guidance.canSteer
                  ? translateApp(
                            "Guidance must be text only and at most {{count}} characters.",
                            {
                              count:
                                guidance.maxChars.toLocaleString(appLocale()),
                            },
                          )
                        : translateApp(
                            "Keep the message under 32,768 characters.",
                          )}
              </Label>
            ) : null}
          </ComposerDictationFrame>
        )}
      </ChatComposerDock>

      <Sheet
        visible={!!sheet && sheet !== "permissions"}
        scroll={sheet !== "agents"}
        title={translateApp("Choose agent")}
              onDismiss={finishPickerDismissal}
        onClose={() => setSheet(undefined)}
      >
        {sheet === "agents" ? (
          <WorkspaceAgentPicker
            key={getAuthEpoch()}
            visible
            current={{
              kind: "agent",
              agentId: currentAgent?.id ?? assistant.agentId,
              conversationId: assistant.conversationId,
            }}
            onCreateAgent={() => {}}
            onCreateGroup={() => {}}
            scrollProps={{
              contentContainerStyle: styles.sheetContent,
              keyboardShouldPersistTaps: "handled",
            }}
            scrollHeader={
              <Card>
                <Label style={styles.sheetSection}>
                        {translateApp("This thread")}
                      </Label>
                <Label>{chatTitle}</Label>
                <Label muted>{agentName}</Label>
                {conversation ? (
                  <Label muted>
                    {translateApp("{{time}} · {{count}} messages", { time: formatDate(conversation.last_message_at), count: conversation.message_count})}</Label>
                ) : null}
                <View style={styles.row}>
                  <ActionButton
                    compact
                    label={translateApp("Details")}
                          variant="secondary"
                    onPress={() => {
                      openDetails();
                    }}
                  />
                  <ActionButton
                    compact
                    label={translateApp("History")}
                          variant="secondary"
                    onPress={() => {
                      afterPickerDismissal(() =>
                        navigation.push("AssistantHistory", {
                          agentId: currentAgent?.id ?? assistant.agentId,
                        }),
                      );
                    }}
                  />
                </View>
              </Card>
            }
            scrollFooter={
              <ActionButton
                label={translateApp("Manage agents")}
                      variant="secondary"
                onPress={() => {
                  afterPickerDismissal(() =>
                    navigation.dispatch(workspaceNavigateAction("Agents")),
                  );
                }}
              />
            }
            onSelect={(target) => {
              if (target.kind !== "agent" || newChatDisabled) return;
              const agent = assistant.agents.find(
                (row) => row.id === target.agentId,
              );
              if (
                !agent ||
                agent.can_use !== true ||
                agent.status === "destroyed"
              )
                return;
              const sameThread =
                !!target.conversationId &&
                target.conversationId === assistant.conversationId &&
                (target.agentId === currentAgent?.id ||
                  target.agentId === assistant.agentId);
              if (!sameThread) {
                setComposerGeneration((value) => value + 1);
                assistant.openConversation(target.conversationId);
                navigation.setParams({
                  ...(target.conversationId
                    ? { home: false, draftId: undefined }
                    : newAssistantChatParams(agent.id)),
                  agentId: agent.id,
                  conversationId: target.conversationId,
                  acknowledgementId: undefined,
                  draft: !target.conversationId,
                  openLatest: false,
                });
              }
              setSheet(undefined);
            }}
          />
        ) : null}
      </Sheet>
    </View>
          <RightPanelRegistration>{rightPanel}</RightPanelRegistration>
          <RightPanelSlot />
        </View>
      </RightPanelProvider>
      {uploads.sourcePicker && <AttachmentSourcePicker {...uploads.sourcePicker} />}
    </WorkspacePage>
  );
}

const SHEET_TOP_PADDING = 20;
const SHEET_HEADER_HEIGHT = 44; // The Close target; the title line is shorter.

function Sheet({
  visible,
  title,
  onClose,
  children,
  scroll = true,
  onDismiss,
}: {
  scroll?: boolean;
  onDismiss?: () => void;
  visible: boolean;
  title: string;
  onClose: () => void;
  children: React.ReactNode;
}) {
  useAppLanguage();
  const { colors } = useTheme();
  const reducedMotion = useReducedMotion();
  const insets = useSafeAreaInsets();
  const { width, height } = useWindowDimensions();
  // A compact page sheet spans the window. Beside the corner cluster its
  // header sits flush at the top, left of the status column, and its
  // full-width body starts below the cluster.
  const cornerSensor =
    useContext(WorkspaceCornerSensorContext) &&
    width < CENTERED_SHEET_MIN_WIDTH;
  const band = workspaceHeaderBand(
    SHEET_TOP_PADDING,
    cornerSensor,
    workspaceStatusCluster({ platform: Platform.OS, width, height, rightInset: insets.right }),
    SHEET_HEADER_HEIGHT,
  );
  // Both Duo postures: the same bottom sheet as Settings, ending before the
  // quick rail's column (a native page sheet always spans the window). The
  // surface owns its travel, scrim, drag handle and dismissal.
  const railReserve = workspaceSheetRailReserve({
    platform: Platform.OS,
    width,
    height,
    rightInset: insets.right,
  });
  const surface = useRef<WorkspaceSheetHandle | null>(null);
  if (railReserve > 0)
    return (
      <Modal
        visible={visible}
        transparent
        animationType="none"
        onRequestClose={() => surface.current?.dismiss()}
        onDismiss={onDismiss}
      >
        <WorkspaceSheetSurface controller={surface} onClose={onClose}>
          <View testID="duo-chat-sheet" style={styles.sheet}>
            <View style={styles.sheetHeader}>
              <Text
                accessibilityRole="header"
                style={[styles.sheetTitle, { color: colors.textPrimary }]}
              >
                {title}
              </Text>
              <IconButton
                label={translateApp("Close {{title}}", { title: title })}
                onPress={() => surface.current?.dismiss()}
              >
                <X size={22} color={colors.textSecondary} />
              </IconButton>
            </View>
            {scroll ? (
              <ScrollView
                keyboardShouldPersistTaps="handled"
                contentContainerStyle={styles.sheetContent}
              >
                {children}
              </ScrollView>
            ) : (
              <View style={styles.fill}>{children}</View>
            )}
          </View>
        </WorkspaceSheetSurface>
      </Modal>
    );
  return (
    <Modal
      visible={visible}
      animationType={reducedMotion ? "none" : "slide"}
      presentationStyle="pageSheet"
      onRequestClose={onClose}
      onDismiss={onDismiss}
    >
      <SafeAreaView
        edges={Platform.OS === "android" ? ["top"] : []}
        style={[
          styles.sheet,
          {
            backgroundColor: colors.bg,
            paddingTop: cornerSensor ? band.paddingTop : 20,
          },
        ]}
      >
        <View
          style={[
            styles.sheetHeader,
            cornerSensor && {
              paddingRight: workspaceHeaderRightPadding(insets.right, 20),
            },
            { marginBottom: band.paddingBottom },
          ]}
        >
          <Text
            accessibilityRole="header"
            style={[styles.sheetTitle, { color: colors.textPrimary }]}
          >
            {title}
          </Text>
          <IconButton label={translateApp("Close {{title}}", {
              title: title,
            })} onPress={onClose}>
            <X size={22} color={colors.textSecondary} />
          </IconButton>
        </View>
        {scroll ? (
          <ScrollView
            keyboardShouldPersistTaps="handled"
            contentContainerStyle={styles.sheetContent}
          >
            {children}
          </ScrollView>
        ) : (
          <View style={styles.fill}>{children}</View>
        )}
      </SafeAreaView>
    </Modal>
  );
}

export function transcriptListKey(
  conversationId: string | undefined,
  fontScale: number,
) {
  return `${conversationId ?? "new-chat"}:${fontScale}`;
}

function formatDate(value: string) {
  const date = new Date(value);
  return Number.isNaN(date.getTime())
    ? ""
    : date.toLocaleString(appLocale(), {
        month: "short",
        day: "numeric",
        hour: "2-digit",
        minute: "2-digit",
      });
}
const styles = {
  ...chatSurfaceStyles,
  ...StyleSheet.create({
    headerActions: { flexDirection: "row", alignItems: "center" },
    skillTurn: { gap: 10 },
    skillBlock: { gap: 10 },
    assistantColumns: {
      flex: 1,
      minWidth: 0,
      flexDirection: "row",
      gap: 0,
    },
    assistantMain: { flex: 1, minWidth: 0, minHeight: 0 },
    turnActions: { flexDirection: "row", flexWrap: "wrap", gap: 8 },
    metadata: { fontSize: 11 },
    runningActivity: { flexShrink: 1, fontSize: 11 },
    welcome: { alignItems: "center", paddingVertical: 100 },
    welcomeTitle: {
      fontFamily: fonts.displaySemi,
      fontSize: 24,
      lineHeight: 32,
      textAlign: "center",
    },
    welcomeBody: {
      fontFamily: fonts.bodyRegular,
      fontSize: 15,
      lineHeight: 22,
      textAlign: "center",
      maxWidth: 300,
      marginTop: 10,
    },
    thinking: { alignSelf: "flex-start", marginVertical: 10 },
    sheet: { flex: 1 },
    sheetHeader: {
      flexDirection: "row",
      alignItems: "center",
      justifyContent: "space-between",
      paddingHorizontal: 20,
      gap: 16,
    },
    sheetSection: { fontFamily: fonts.bodySemi, fontSize: 13 },
    sheetTitle: { fontFamily: fonts.displaySemi, fontSize: 22, lineHeight: 30 },
    sheetContent: { padding: 20, paddingBottom: 40, gap: 14 },
  }),
};
