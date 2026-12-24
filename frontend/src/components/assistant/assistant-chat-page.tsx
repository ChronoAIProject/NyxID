import { TextBlock } from "./blocks/text-block";
import { sanitizeAssistantMessageContent } from "@/lib/assistant/chat-content";
import { moodInputFor, settledReplyOf, useAgentMood } from "@/lib/assistant/use-agent-mood";
import { usePublishAgentActivity, useRosterActivity } from "@/hooks/use-agent-activity";
import { useUiTranslation } from "@/i18n/use-ui-translation";
import { conversationDisplayTitle } from "@/lib/assistant/channel-thread-presentation";
import { translateUi } from "@/i18n/use-ui-translation";
import { translateErrorMessage } from "@/lib/error-messages";
import { NyxAgentRequestLinks } from "./nyxagent-request-links";
import { CmaSessionIndicator } from "./cma-session-card";
import { useConnectionDown } from "@/hooks/use-connection-down";
import { SharedConsentDecision } from "./shared-consent-decision";
import { DecisionStack } from "./decision-stack";
import { useChatDecisions } from "@/hooks/use-chat-decisions";
import { chatApprovalDecision, decisionMessageId, pendingChatApproval, type PendingChatDecision } from "@/lib/assistant/pending-decisions";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import type { PreparedMicrophone } from "@/lib/microphone-capture";
import { navigateWithBuildUpdate } from "@/lib/build-update-navigation";
import { AssistantErrorNotice } from "./assistant-error-notice";
import { assistantErrorSummary, withAssistantTrace } from "@/lib/assistant/request-error";
import { isAdmittedSendError } from "@/lib/assistant/send-admission";
import { parseAccountPanelSearch } from "@/lib/assistant/account-panel-search";
import { ConversationMachineDesktops, MachinePane, MachinePaneToggle } from "./machine-desktop-panel";
import { useConversationDesktops } from "@/hooks/use-machines";
import { useMediaQuery } from "@/hooks/use-media-query";
import { useMachinePaneStore } from "@/stores/machine-pane-store";
import { ReviewCardNavigation, ReviewCardTarget } from "./review-card-target";
import { NyxAgentAcknowledgementCard } from "./nyxagent-acknowledgement-card";
import { NyxBotEventNotice, NyxBotOrchestratorMessage } from "./nyxbot-messages";
import {
  ChannelBadge,
  PendingEventsNote,
  ThreadHeader,
  ThreadPanels,
  WaitingNote,
} from "./nyxbot-agent-panels";
import { AgentDetailsSheet } from "./nyxbot-agent-details";
import { NewAgentDialog } from "./nyxbot-agent-forms";
import { NewGroupDialog } from "./nyxbot-group-forms";
import { NyxAgentGroupPage } from "./nyxbot-group-view";
import { OrgGuestConversationPage } from "./org-guest-conversation-page";
import { orgGuestConversationId } from "@/schemas/org-guest-conversation";
import { VoiceCaptionText } from "./voice-captions";
import {
  mergeVoiceCaptions,
  voiceDeliveryRevision,
  type VoiceCaption,
  type VoiceView,
} from "./voice-caption-state";
import { LazyVoicePanel as VoicePanel } from "./lazy-voice-panel";
import { workspaceSetupEnabled } from "@/hooks/use-workspace-setup";
import { useFeature } from "@/hooks/use-feature-flag";
import { useNyxBotSettings } from "@/hooks/use-nyxbot-agents";
import { NyxBotHome } from "./nyxbot-home";
import { AgentAvatar } from "./nyxbot-agent-avatar";
import { nyxBotOf, selectedAgentOf, useNyxBotAgents } from "@/hooks/use-nyxbot-agents";
import { useNyxBotGroups } from "@/hooks/use-nyxbot-groups";
import {
  agentHandle,
  agentTitle,
  effectiveAccessMode,
  groupWithDisplayNames,
  withDisplayName,
} from "@/lib/assistant/nyxbot-labels";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import type { NyxAgentConversationAgent } from "@/schemas/assistant-nyxagent";
import { ApprovalCard } from "@/components/assistant/blocks/approval-card";
import { AssistantLinkModalHost } from "@/components/assistant/assistant-link-modals";
import { NyxBotHandoffContext } from "@/lib/assistant/nyxbot-handoff-context";
import { startNyxBotHandoff } from "@/lib/assistant/nyxbot-handoff";
import { completePlatformSetup } from "@/lib/assistant/platform-setup";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import {
  lazy,
  memo,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";
import { useNavigate, useRouterState } from "@tanstack/react-router";
import { toast } from "sonner";
import { AssistantShell } from "@/components/assistant/assistant-shell";
import { AssistantEngineSidebar } from "@/components/assistant/assistant-engine-sidebar";
import { useNyxAgentAssistantChat } from "@/hooks/use-assistant-nyxagent";
import { Button } from "@/components/ui/button";
import { AssistantWireLogAction } from "@/components/assistant/assistant-wire-log-panel";
import { ChatActorControls } from "@/components/assistant/chat-actor-controls";
import { NyxAgentComposer } from "@/components/assistant/nyxagent-composer";
import { CreditContext, useCreditNotice } from "@/hooks/use-credit-notice";
import { ChatComposer } from "@/components/assistant/chat-composer";
import { ChatMessageBubble, ChatMessageEntry, ChatMessageList, ReplyAvatarContext } from "@/components/assistant/chat-message";
import { TallComposerContext } from "@/components/assistant/chat-composer";
import { CardLanguageContext, useCardCatalog, useCardLanguageChoice } from "./card-language";
import { conversationCardLanguage } from "@/lib/assistant/card-language";
import { resolveLanguage } from "@/i18n/language";
import { WorkingContextPanel } from "@/components/assistant/working-context-panel";
import type { ChatMessage, ChatSessionState } from "@/lib/assistant/chat-types";
import {
  DirectChatControls,
  DirectModeBanner,
  DIRECT_MODE_COPY,
} from "@/components/assistant/direct-chat-controls";
import { useAssistantChat } from "@/hooks/use-assistant-chat";
import { useDirectAssistantChat } from "@/hooks/use-assistant-direct";
import { isLegacyConversationId } from "@/lib/assistant/conversation-ids";
import { markChatActivity } from "@/lib/assistant/connect-watch";
import { directAssistantTransport } from "@/lib/assistant/direct-transport";
import { parseAssistantSearch, type AssistantSearch } from "@/lib/assistant/search";
import { PinnedSkillsetOverview } from "./skillset-overview";
import { skillsetWorkflowState } from "@/lib/assistant/skillset-workflow-status";
import {
  useAssistantOnboarding,
  useHideSuggestions,
  useShowSuggestions,
} from "@/hooks/use-assistant-onboarding";
import { FirstRunIntro } from "./onboarding/first-run-intro";
import { GuidedTour } from "./onboarding/guided-tour";
import type { NextStep } from "@/schemas/assistant-onboarding";
import { useAuthStore } from "@/stores/auth-store";
import type { Conversation } from "@/types/assistant";

const MockScenariosAction = import.meta.env.DEV
  ? lazy(() =>
      import("@/components/assistant/mock-scenarios-action").then((module) => ({
        default: module.MockScenariosAction,
      })),
    )
  : null;

function sidebarConversation(
  conversation: ReturnType<
    typeof useAssistantChat
  >["visibleConversations"][number],
): Conversation {
  return {
    id: conversation.id,
    title: conversation.title,
    created_at: conversation.createdAt,
    last_message_at: conversation.updatedAt,
    message_count: conversation.messageCount,
    llm_route: conversation.llmRoute,
    llm_model: conversation.llmModel,
  };
}

export function AevatarAssistantMessageList({ session, bottomInset, footer, notice, projectionVersion, emptyDescription }: { readonly session: ChatSessionState | null; readonly bottomInset: number; readonly footer?: React.ReactNode; readonly notice?: React.ReactNode; readonly projectionVersion?: string; readonly emptyDescription?: React.ReactNode }) {
  useUiTranslation(); return <ChatMessageList session={session} bottomInset={bottomInset} footer={footer} notice={notice} projectionVersion={projectionVersion} emptyDescription={emptyDescription} />; }

export function VoiceMessageGroupContent({
  message,
  liveCaptions,
  playbackMs,
}: {
  readonly message: ChatMessage;
  readonly liveCaptions: readonly VoiceCaption[];
  readonly playbackMs: number;
}) {
  return (
    <>
      {message.voiceGroup?.map((segment) => {
        const live = liveCaptions.find((caption) => caption.id === segment.id);
        return (
          <div
            key={segment.id}
            id={segment.id === message.id ? undefined : `message-${segment.id}`}
            className="mt-3 first:mt-0"
          >
            {live ? (
              <VoiceCaptionText caption={live} playbackMs={playbackMs} />
            ) : (
              <TextBlock text={sanitizeAssistantMessageContent(segment.content)} />
            )}
          </div>
        );
      })}
    </>
  );
}

/** How the NyxAgent thread page renders an assistant reply: the entry with
 * author header and feedback controls, and Retry for a failed reply. */
export function NyxAgentAssistantEntry({
  message,
  conversationId,
  retry,
  checkRecovery,
  selectedDecisionId,
  contentOverride,
}: {
  readonly message: import("@/lib/assistant/chat-types").ChatMessage;
  readonly conversationId: string | undefined;
  readonly retry: (messageId: string) => Promise<void>;
  readonly checkRecovery: (messageId: string) => Promise<unknown>;
  readonly selectedDecisionId?: string;
  readonly contentOverride?: React.ReactNode;
}) {
  useUiTranslation();
  return (
    <ChatMessageEntry
      message={message}
      contentOverride={contentOverride}
      selectedDecisionId={selectedDecisionId}
      conversationId={conversationId}
      feedbackEnabled
      onRetry={message.status === "error" && message.recovery?.status === "available"
        ? () => retry(message.id) : undefined}
      onCheckRecovery={message.status === "error" &&
        (!message.recovery || ["turn_active", "status_unavailable"].includes(message.recovery.reason))
        ? () => checkRecovery(message.id) : undefined}
    />
  );
}

/** A user message the owner wrote in a chat app, not here. */
export function ChannelUserEntry({
  message,
  platform,
}: {
  readonly message: import("@/lib/assistant/chat-types").ChatMessage;
  readonly platform: string;
}) {
  useUiTranslation();
  return (
    <div className="flex flex-col items-end gap-1">
      <ChannelBadge platform={platform} />
      <ChatMessageBubble message={message} />
    </div>
  );
}

const WorkspaceProposals = lazy(() => import("./workspace-setup"));

export function NyxAgentThreadMessageList({ footer, session, bottomInset, renderMessage, projectionVersion, notice, introduction, emptyDescription, focusMessageId }: { readonly footer?: React.ReactNode; readonly session: ChatSessionState | null; readonly bottomInset: number; readonly renderMessage?: (message: import("@/lib/assistant/chat-types").ChatMessage) => React.ReactNode; readonly projectionVersion?: string; readonly notice?: React.ReactNode; readonly introduction?: React.ReactNode; readonly emptyDescription?: React.ReactNode; readonly focusMessageId?: string }) {
  useUiTranslation(); return <ChatMessageList session={session} bottomInset={bottomInset} footer={footer} feedbackEnabled renderMessage={renderMessage} projectionVersion={projectionVersion} notice={notice} introduction={introduction} emptyDescription={emptyDescription} focusMessageId={focusMessageId} />; }

export function AssistantChatPage() {
  useUiTranslation();
  const navigate = useNavigate();
  const user = useAuthStore((state) => state.user);
  const selectedConversationId = useRouterState({
    select: (state) =>
      parseAssistantSearch(state.location.search as Record<string, unknown>).c,
  });
  const drafting = useRouterState({
    select: (state) =>
      parseAssistantSearch(state.location.search as Record<string, unknown>)
        .draft === true,
  });
  const fixtureMode = Boolean(
    import.meta.env.DEV &&
      typeof window !== "undefined" &&
      new URLSearchParams(window.location.search).get("mock") === "1",
  );
  const selectedId = drafting ? undefined : selectedConversationId;
  const composerRef = useRef<HTMLDivElement>(null);
  const [composerHeight, setComposerHeight] = useState(0);
  const [composerFocusRequest, setComposerFocusRequest] = useState(0);

  const adoptConversation = useCallback(
    (conversationId: string) => {
      void navigate({
        to: "/assistant",
        search: (previous) => ({ ...parseAccountPanelSearch(previous), c: conversationId, ...(fixtureMode ? { mock: 1 as const } : {}) }),
        replace: true,
      });
    },
    [fixtureMode, navigate],
  );
  const repairMissingConversation = useCallback(() => {
    void navigate({
      to: "/assistant",
      search: (previous) => ({ ...parseAccountPanelSearch(previous), ...(fixtureMode ? { mock: 1 as const } : {}) }),
      replace: true,
    });
  }, [fixtureMode, navigate]);
  const chat = useAssistantChat({
    selectedConversationId: selectedId,
    onConversationAdopted: adoptConversation,
    onConversationMissing: repairMissingConversation,
  });

  useLayoutEffect(() => {
    const element = composerRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      setComposerHeight(entries[0]?.contentRect.height ?? 0);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  const conversations = useMemo(
    () => chat.visibleConversations.map(sidebarConversation),
    [chat.visibleConversations],
  );
  const actorActive = Boolean(
    chat.projection?.activeTurn?.status === "active" ||
    chat.projection?.task?.status === "active",
  );
  const title = chat.session?.title ?? "New chat";
  const readOnly = Boolean(
    chat.session?.conversationId &&
    isLegacyConversationId(chat.session.conversationId),
  );
  const draftKey = chat.session?.conversationId
    ? `conv:${chat.session.conversationId}`
    : null;

  function selectConversation(conversationId: string) {
    setComposerFocusRequest((value) => value + 1);
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: {
        c: conversationId,
        ...(fixtureMode ? { mock: 1 } : {}),
      },
    }));
  }

  function createNewChat() {
    setComposerFocusRequest((value) => value + 1);
    chat.newChat();
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: {
        draft: true,
        ...(fixtureMode ? { mock: 1 } : {}),
      },
    }));
  }

  async function deleteConversation(conversationId: string) {
    if (chat.isConversationStreaming(conversationId)) return;
    try {
      await chat.deleteConversation(conversationId);
      if (selectedId === conversationId) {
        void navigate({
          to: "/assistant",
          search: (fixtureMode ? { mock: 1 } : {}),
        });
      }
    } catch (error) {
      toast.error(translateErrorMessage("Could not delete the chat"), {
        description:
          error instanceof Error
            ? error.message
            : "The assistant backend did not respond. Try again.",
      });
      throw error;
    }
  }

  async function send(content: string) {
    markChatActivity();
    try {
      if (actorActive) await chat.steer(content);
      else await chat.send(content);
    } catch (error) {
      toast.error(translateErrorMessage("The message was not delivered"), {
        description:
          error instanceof Error
            ? error.message
            : "The assistant backend did not respond. Try again.",
      });
      throw error;
    }
  }

  const actorControls = readOnly ? null : (
    <ChatActorControls
      projection={chat.projection}
      disabled={chat.controlBusy || !chat.controlReady}
      actionOverrides={chat.actionOverrides}
      onResolveInput={chat.resolveInput}
      onResolveApproval={chat.resolveApproval}
      onResolvePlan={chat.resolvePlan}
      onStop={chat.stop}
      onControlStep={chat.controlStep}
      onActionProgress={(requestId, active) =>
        chat.setActionOverride(requestId, active ? "in_progress" : "pending")
      }
      onBlockAction={(requestId, note) =>
        chat.setActionOverride(requestId, "blocked", note)
      }
      onResolveAction={chat.reportAction}
    />
  );
  const sidebar = (
    <AssistantEngineSidebar engine="actor"
      conversations={conversations}
      activeConversationId={chat.session?.conversationId}
      onNewChat={createNewChat}
      onSelect={selectConversation}
      onDelete={deleteConversation}
      notice={
        chat.listError
          ? translateUi("Could not load chats. {{message}}", { message: translateErrorMessage(chat.listError) })
          : undefined
      }
    />
  );
  const threadNotice = readOnly
    ? "This legacy conversation is read-only. You can view or delete it, but it cannot be continued."
    : chat.detailState.status === "missing"
      ? "This chat has no saved transcript yet. You can keep chatting."
      : chat.detailState.status === "error"
        ? translateUi("Could not load earlier messages. {{message}}", { message: chat.detailState.message })
        : undefined;

  return (
    <AssistantShell
      resizableContent
      title={title}
      sidebar={sidebar}
      headerActions={
        <>
          {MockScenariosAction ? (
            <Suspense fallback={null}>
              <MockScenariosAction />
            </Suspense>
          ) : null}
          <AssistantWireLogAction
            activeConversationId={chat.session?.conversationId ?? null}
          />
        </>
      }
    >
      <div className="relative flex h-full min-h-0 flex-col">
        {chat.detailState.status === "loading" &&
        !(chat.session?.messages.length ?? 0) ? (
          <div className="flex flex-1 items-center justify-center text-14 text-text-tertiary">{translateUi("Loading conversation...")}</div>
        ) : (
          <AssistantLinkModalHost>
            <ChatMessageList
              session={chat.session}
              bottomInset={composerHeight}
              footer={actorControls}
              notice={threadNotice}
              projectionVersion={`${String(chat.projection?.stateVersion ?? 0)}:${String(chat.projection?.progressSequence ?? 0)}`}
            />
          </AssistantLinkModalHost>
        )}
        <div ref={composerRef} className="absolute inset-x-0 bottom-0 z-10">
          <ChatComposer
            active={chat.isStreaming || actorActive}
            allowActiveInput={actorActive && chat.controlReady}
            sending={chat.isStreaming || chat.controlBusy}
            disabled={readOnly}
            ownerUserId={user?.id ?? null}
            draftKey={draftKey}
            focusRequest={composerFocusRequest}
            onSend={send}
            onStop={chat.stop}
          />
        </div>
      </div>
    </AssistantShell>
  );
}

export function DirectAssistantChatPage() {
  useUiTranslation();
  const navigate = useNavigate();
  const user = useAuthStore((state) => state.user);
  const selectedConversationId = useRouterState({
    select: (state) =>
      parseAssistantSearch(state.location.search as Record<string, unknown>).c,
  });
  const drafting = useRouterState({
    select: (state) =>
      parseAssistantSearch(state.location.search as Record<string, unknown>)
        .draft === true,
  });
  const selectedId = drafting ? undefined : selectedConversationId;
  const composerRef = useRef<HTMLDivElement>(null);
  const [composerHeight, setComposerHeight] = useState(0);
  const [composerFocusRequest, setComposerFocusRequest] = useState(0);

  const adoptConversation = useCallback(
    (conversationId: string) => {
      void navigate({
        to: "/assistant",
        search: (previous) => ({ ...parseAccountPanelSearch(previous), c: conversationId }),
        replace: true,
      });
    },
    [navigate],
  );
  const chat = useDirectAssistantChat({
    selectedConversationId: selectedId,
    onConversationAdopted: adoptConversation,
  });
  useLayoutEffect(() => {
    const element = composerRef.current;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      setComposerHeight(entries[0]?.contentRect.height ?? 0);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    if (!chat.isMissing) return;
    void navigate({
      to: "/assistant",
      search: (previous) => ({ ...parseAccountPanelSearch(previous), draft: true }),
      replace: true,
    });
  }, [chat.isMissing, navigate]);

  function selectConversation(conversationId: string) {
    setComposerFocusRequest((value) => value + 1);
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: { c: conversationId },
    }));
  }

  function createNewChat() {
    setComposerFocusRequest((value) => value + 1);
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: { draft: true },
    }));
  }

  async function deleteConversation(conversationId: string) {
    if (
      directAssistantTransport.getHistorySnapshot(conversationId)?.activeTurn
        ?.status === "running"
    ) {
      return;
    }
    try {
      await chat.deleteConversation(conversationId);
      if (selectedId === conversationId) createNewChat();
    } catch (error) {
      toast.error(translateErrorMessage("Could not delete the chat"), {
        description:
          error instanceof Error
            ? error.message
            : "The direct chat store did not respond. Try again.",
      });
      throw error;
    }
  }

  async function send(content: string) {
    markChatActivity();
    try {
      await chat.send(content);
    } catch (error) {
      toast.error(translateErrorMessage("The message was not delivered"), {
        description:
          error instanceof Error
            ? error.message
            : "The direct model did not respond. Try again.",
      });
      throw error;
    }
  }

  const draftKey = chat.session.conversationId
    ? `conv:${chat.session.conversationId}`
    : "screen:direct:assistant";
  const sidebar = (
    <AssistantEngineSidebar engine="direct"
      conversations={chat.conversations}
      activeConversationId={chat.session.conversationId}
      onNewChat={createNewChat}
      onSelect={selectConversation}
      onDelete={deleteConversation}
    />
  );

  return (
    <AssistantShell
      resizableContent
      title={chat.session.title}
      sidebar={sidebar}
      headerActions={
        <AssistantWireLogAction
          activeConversationId={chat.session.conversationId ?? null}
        />
      }
    >
      <div className="relative flex h-full min-h-0 flex-col">
        <DirectModeBanner />
        <AssistantLinkModalHost>
        <AevatarAssistantMessageList
          session={chat.session}
          bottomInset={composerHeight}
          emptyDescription={DIRECT_MODE_COPY}
        />
        </AssistantLinkModalHost>
        <div ref={composerRef} className="absolute inset-x-0 bottom-0 z-10">
          <ChatComposer
            active={chat.isStreaming}
            sending={chat.isStreaming}
            ownerUserId={user?.id ?? null}
            draftKey={draftKey}
            focusRequest={composerFocusRequest}
            controls={
              <DirectChatControls
                conversationId={chat.session.conversationId}
                disabled={chat.isStreaming}
              />
            }
            onSend={send}
            onStop={chat.stop}
          />
        </div>
      </div>
    </AssistantShell>
  );
}

/**
 * The NyxAgent engine: a group chat (`?g=`), a thread (`?c=`, `?draft`,
 * `?agent=`), or the NyxBot home when none of those are set.
 */
const ThreadComposer = memo(NyxAgentComposer);

export function NyxAgentAssistantChatPage() {
  useUiTranslation();
  const search = useRouterState({
    select: (state) => parseAssistantSearch(state.location.search as Record<string, unknown>),
  });
  if (search.g) {
    return <NyxAgentGroupPage key={search.g} groupId={search.g} mock={Boolean(search.mock)} />;
  }
  if (!search.draft && search.c && orgGuestConversationId.test(search.c)) {
    return <OrgGuestConversationPage key={search.c} id={search.c} />;
  }
  return <NyxAgentThreadPage />;
}

function NyxAgentThreadPage() {
  const { i18n } = useUiTranslation();
  const voiceFlagEnabled = useFeature("assistant:voice");
  const nyxBotSettings = useNyxBotSettings();
  const [voiceSettingsOpen, setVoiceSettingsOpen] = useState(false);
  const [voiceBinding, setVoiceBinding] = useState<{
    threadId: string;
    actorId?: string;
    token: string;
    preparation?: PreparedMicrophone;
    settingsRequest?: number;
  } | null>(null);
  const voiceBindingRef = useRef(voiceBinding);
  const voicePageMounted = useRef(false);
  useEffect(() => {
    voicePageMounted.current = true;
    return () => {
      voicePageMounted.current = false;
      queueMicrotask(() => {
        if (!voicePageMounted.current)
          voiceBindingRef.current?.preparation?.close();
      });
    };
  }, []);
  const voicePanelRef = useRef<HTMLDivElement>(null);
  const [voiceView, setVoiceView] = useState<VoiceView | null>(null);
  const user = useAuthStore((state) => state.user);
  const setVoiceThread = useCallback((id?: string, preparation?: PreparedMicrophone) => {
    const existing = voiceBindingRef.current;
    if (id && existing?.threadId === id && existing.actorId === user?.id) {
      if (preparation) {
        existing.preparation?.close();
        preparation.handoff();
        const binding = { ...existing, preparation };
        voiceBindingRef.current = binding;
        setVoiceBinding(binding);
      } else if (!voiceView?.active) {
        const binding = {
          ...existing,
          settingsRequest: (existing.settingsRequest ?? 0) + 1,
        };
        voiceBindingRef.current = binding;
        setVoiceBinding(binding);
      }
      voicePanelRef.current
        ?.querySelector<HTMLButtonElement>("button")
        ?.focus();
      return;
    }
    preparation?.handoff();
    existing?.preparation?.close();
    const binding = id
      ? {
          threadId: id,
          actorId: user?.id,
          token: crypto.randomUUID(),
          preparation,
          settingsRequest: preparation ? 0 : 1,
        }
      : null;
    voiceBindingRef.current = binding;
    setVoiceBinding(binding);
    if (!binding)
      setVoiceView((view) =>
        view
          ? {
              ...view,
              active: false,
              activity: {
                ...view.activity,
                input: 0,
                output: 0,
                bands: Array<number>(24).fill(0),
              },
            }
          : null,
      );
  }, [user?.id, voiceView?.active]);
  const navigate = useNavigate();
  const search = useRouterState({
    select: (state) => parseAssistantSearch(state.location.search as Record<string, unknown>),
  });
  const selectedId = search.draft ? undefined : search.c;
  const errorScope = `${user?.id}:${selectedId ?? `draft:${search.agent ?? "nyxbot"}`}`;
  const setupIdentityRevision = getAssistantIdentityRevision();
  const [requestError, setRequestError] = useState<{ scope: string; message: string }>();
  const pendingSend = useRef<{ scope: string } | undefined>(undefined);
  // No thread, draft or agent in the URL: the NyxBot home.
  const home = !search.c && !search.draft && !search.agent;
  // Router state is global: while the sidebar navigates to another page this
  // component is still mounted and sees that page's (thread-less) URL.
  const onChatRoute = useRouterState({
    select: (state) => state.location.pathname.replace(/\/+$/, "") === "/assistant",
  });
  function requestConfirmationAgain(id: string, kind: string) {
    setRequestError(undefined);
    void chat.send(`Please request a new ${kind} for expired request ${id}. Recheck the current state and permissions first; do not reuse the expired confirmation.`).catch((error: unknown) => {
      if (!isAdmittedSendError(error)) {
        setRequestError({ scope: errorScope, message: error instanceof Error ? error.message : "Could not request a new confirmation." });
      }
    });
  }
  const [composerElement, setComposerElement] = useState<HTMLDivElement | null>(null);
  // Home shows the composer under its greeting (a slot NyxBotHome renders); threads dock it at the bottom.
  const [homeComposerSlot, setHomeComposerSlot] = useState<HTMLDivElement | null>(null);
  const [composerHeight, setComposerHeight] = useState(0);
  const [focusRequest, setFocusRequest] = useState(0);
  // Identity adoption must not undo navigation performed while the POST waited.
  const selection = useRef(selectedId);
  useLayoutEffect(() => {
    selection.current = selectedId;
  }, [selectedId]);
  const receiveVoiceView = useCallback((view: VoiceView) => {
    if (voiceBindingRef.current?.token !== view.panelId) return;
    setVoiceView((previous) => {
      // End clears the client, while durable history may still be catching up.
      if (
        !view.active &&
        !view.snapshot &&
        previous &&
        previous.panelId === view.panelId
      )
        return {
          ...view,
          snapshot: previous.snapshot,
          activity: {
            ...view.activity,
            playbackMs: Math.max(
              view.activity.playbackMs,
              previous.activity.playbackMs,
            ),
          },
        };
      return view;
    });
  }, []);
  const voiceThread =
    voiceBinding?.actorId === user?.id ? voiceBinding?.threadId : undefined;
  const previousVoiceThread = useRef(selectedId);
  useEffect(() => {
    setVoiceView((view) =>
      view && (view.threadId !== selectedId || view.actorId !== user?.id)
        ? null
        : view,
    );
    const binding = voiceBindingRef.current;
    if (
      binding &&
      (binding.actorId !== user?.id ||
        (previousVoiceThread.current === binding.threadId &&
          selectedId !== binding.threadId) ||
        !onChatRoute)
    ) {
      voiceBindingRef.current?.preparation?.close();
      voiceBindingRef.current = null;
      setVoiceBinding(null);
    }
    previousVoiceThread.current = selectedId;
  }, [selectedId, user?.id, onChatRoute]);
  const adopt = useCallback((id: string) => {
    if (selection.current !== selectedId) return;
    if (pendingSend.current) pendingSend.current.scope = `${user?.id}:${id}`;
    void navigate({
      to: "/assistant",
      search: (previous) => ({ ...parseAccountPanelSearch(previous), c: id, ...(search.mock ? { mock: 1 as const } : {}) }),
      replace: true,
    });
  }, [navigate, search.mock, selectedId, user?.id]);
  const agents = useNyxBotAgents();
  const rosterActivityMood = useRosterActivity(agents.dataUpdatedAt);
  const groups = useNyxBotGroups();
  // The agent whose details sheet was opened from the thread.
  const [detailsAgentId, setDetailsAgentId] = useState<string>();
  const [creating, setCreating] = useState<"agent" | "group">();
  // The open thread's agent, else the agent in the URL, else NyxBot.
  const threadAgent = nyxAgentTransport.getConversation(selectedId)?.agent ?? undefined;
  const selectedAgent = selectedAgentOf(agents.data?.agents, threadAgent?.id, search.agent);
  const voiceEnabled = voiceFlagEnabled && !selectedAgent?.share_role;
  // Names the exact linked agent even when it is not in the list.
  const linkedDetails = Boolean(search.details || search.proposal);
  const openDetailsAgentId =
    detailsAgentId ??
    (linkedDetails ? (search.agent ?? threadAgent?.id ?? selectedAgent?.id) : undefined);

  const draftAgent: NyxAgentConversationAgent | undefined = selectedAgent
    ? {
        id: selectedAgent.id,
        kind: selectedAgent.kind,
        name: selectedAgent.name,
        avatar: selectedAgent.avatar,
        destroyed: selectedAgent.status === "destroyed",
      }
    : undefined;
  const headerSnapshot = selectedId ? threadAgent : draftAgent;
  const currentHeaderAgent = agents.data?.agents.find((agent) => agent.id === headerSnapshot?.id);
  // The roster includes acknowledged appearance edits. A null avatar is an explicit reset.
  const headerAgent = headerSnapshot && currentHeaderAgent
    ? { ...headerSnapshot, avatar: currentHeaderAgent.avatar }
    : headerSnapshot;
  const destroyed = Boolean(headerAgent?.destroyed || selectedAgent?.status === "destroyed");
  const deniedUse = selectedAgent?.can_use === false && !destroyed;
  const chat = useNyxAgentAssistantChat({
    enabled: !deniedUse,
    selectedConversationId: selectedId,
    reviewCardId: search.card,
    runId: search.run,
    onConversationAdopted: adopt,
    threadsAgentId: selectedAgent?.id,
    draftAgent,
  });
  const restricted = deniedUse || chat.historyDenied;
  const restrictedAgentId = deniedUse ? selectedAgent?.id : threadAgent?.id;
  useEffect(() => {
    if (!restricted || !selectedId || !restrictedAgentId) return;
    void navigate({
      to: "/assistant",
      search: (previous) => ({ ...parseAccountPanelSearch(previous), agent: restrictedAgentId, details: "overview" }),
      replace: true,
    }).then(() => {
      nyxAgentTransport.forgetAgent(restrictedAgentId);
    });
  }, [restricted, restrictedAgentId, selectedId, navigate]);
  // Keep rejected retries with the other request failures above the chat.
  const retryFailedMessage = useCallback(async (messageId: string) => {
    if (!selectedId) throw new Error("Select the conversation to retry.");
    setRequestError(undefined);
    try {
      await chat.retry(selectedId, messageId);
    } catch (error) {
      const message = error instanceof Error ? error.message : "Could not retry your message. Try again shortly.";
      // Admitted stream interruptions belong to the transport; history may
      // already have reconciled them by the time this catch runs.
      if (isAdmittedSendError(error)) return;
      setRequestError({ scope: errorScope, message });
      toast.error(translateErrorMessage("Could not retry your message"), {
        description: translateErrorMessage(assistantErrorSummary(message)),
      });
    }
  }, [chat, selectedId, errorScope]);
  const checkFailedMessage = useCallback(async (messageId: string) => {
    if (!selectedId) return;
    await chat.checkRecovery(selectedId, messageId);
  }, [chat, selectedId]);
  useLayoutEffect(() => {
    const element = composerElement;
    if (!element || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      setComposerHeight(entries[0]?.contentRect.height ?? 0);
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [composerElement]);

  // `?agent=` alone (the sidebar's agent rows): open that agent's latest
  // thread. The home never redirects.
  const latestThreadId = chat.conversations[0]?.id;
  useEffect(() => {
    if (
      !onChatRoute || restricted ||
      !search.agent ||
      search.c ||
      search.draft ||
      !chat.threadsLoaded ||
      !latestThreadId
    ) {
      return;
    }
    void navigate({
      to: "/assistant",
      search: (previous) => ({
        ...parseAccountPanelSearch(previous),
        c: latestThreadId,
        ...(linkedDetails ? { agent: search.agent } : {}),
        ...(search.details ? { details: search.details } : {}),
        ...(search.machine ? { machine: search.machine } : {}),
        ...(search.connection ? { connection: search.connection } : {}),
        ...(search.proposal ? { proposal: search.proposal } : {}),
        ...(search.mock ? { mock: 1 as const } : {}),
      }),
      replace: true,
    });
  }, [
    chat.threadsLoaded,
    restricted,
    latestThreadId,
    linkedDetails,
    navigate,
    onChatRoute,
    search.agent,
    search.c,
    search.details,
    search.machine,
    search.connection,
    search.draft,
    search.mock,
    search.proposal,
  ]);

  const navigateTo = useCallback((next: Pick<AssistantSearch, "c" | "draft" | "agent" | "g" | "details">) => {
    void navigateWithBuildUpdate(() => navigate({
      to: "/assistant",
      search: { ...next, ...(search.mock ? { mock: 1 } : {}) },
    }));
  }, [navigate, search.mock]);

  /**
   * Open a thread. Without one, a specialist starts a new thread and NyxBot
   * returns to its home (where the composer starts a new NyxBot thread).
   */
  const go = useCallback((id?: string) => {
    setVoiceSettingsOpen(false);
    setVoiceThread(undefined);
    setFocusRequest((value) => value + 1);
    if (id) navigateTo({ c: id });
    else if (selectedAgent?.kind === "specialist") {
      navigateTo({ draft: true, agent: selectedAgent.id });
    } else navigateTo({});
  }, [navigateTo, selectedAgent?.kind, selectedAgent?.id, setVoiceThread]);

  // Keep the frame's controls stable while only the transcript changes.
  const { deleteConversation, renameConversation } = chat;
  const sidebar = useMemo(() => (
    <AssistantEngineSidebar
      engine="nyxagent"
      conversations={[]}
      activeConversationId={restricted ? undefined : selectedId}
      onNewChat={restricted ? () => navigateTo({}) : () => go()}
      onSelect={go}
      onDelete={deleteConversation}
    />
  ), [deleteConversation, go, navigateTo, restricted, selectedId]);
  const renameTitle = useMemo(() => selectedId && !destroyed
    ? (title: string) => renameConversation(selectedId, title)
    : undefined, [selectedId, destroyed, renameConversation]);

  const { send, stop } = chat;
  const sendMessage = useCallback(async (text: string, uploads?: Parameters<typeof send>[1], model?: string) => {
    const sending = { scope: errorScope };
    pendingSend.current = sending;
    setRequestError(undefined);
    try {
      await send(text, uploads, model);
    } catch (error) {
      // Keep admission marked for upload/draft handling, but do not copy a
      // transient stream notice into a permanent component error or toast.
      if (isAdmittedSendError(error)) throw error;
      const message =
        error instanceof Error
          ? error.message
          : "NyxBot is temporarily unavailable. Try again shortly.";
      setRequestError({ scope: sending.scope, message });
      toast.error(
        translateErrorMessage("Could not send your message"),
        {
          description: assistantErrorSummary(message),
        },
      );
      throw error;
    } finally {
      if (pendingSend.current === sending)
        pendingSend.current = undefined;
    }
  }, [errorScope, send]);

  const stopMessage = useCallback(async () => {
    setRequestError(undefined);
    try {
      await stop();
    } catch (error) {
      const message = error instanceof Error
        ? error.message
        : "Could not stop NyxBot. Try again shortly.";
      setRequestError({ scope: errorScope, message });
      toast.error(translateErrorMessage("Could not stop NyxBot"), {
        description: translateErrorMessage(assistantErrorSummary(message)),
      });
    }
  }, [errorScope, stop]);

  const composerScope = useMemo(() => ({
    kind: "conversations" as const,
    id: selectedId,
    agentId: headerAgent?.id,
  }), [selectedId, headerAgent?.id]);
  const openVoiceSettings = useCallback(() => setVoiceSettingsOpen(true), []);
  const voiceReady = Boolean(nyxBotSettings.data?.voice && !nyxBotSettings.isError && !nyxBotSettings.isPending);
  const prepareVoice = useCallback(() => {
    if (!voiceReady) openVoiceSettings();
    return voiceReady;
  }, [openVoiceSettings, voiceReady]);
  const startVoice = useCallback(async (id: string, preparation?: PreparedMicrophone) => {
    if (
      preparation?.isClosed ||
      selection.current !== selectedId ||
      useAuthStore.getState().user?.id !== user?.id
    ) {
      preparation?.close();
      return;
    }
    setVoiceThread(id, preparation);
    adopt(id);
  }, [adopt, selectedId, setVoiceThread, user?.id]);

  // First-run intro and next steps. A step's prompt goes to NyxBot from its
  // home, so a step started elsewhere returns home first.
  const onboarding = useAssistantOnboarding(onChatRoute && !search.mock);
  const hideSuggestions = useHideSuggestions();
  const showSuggestions = useShowSuggestions();
  const [introOpen, setIntroOpen] = useState(false);
  const [touring, setTouring] = useState(false);
  useEffect(() => {
    if (!home || !search.tour || !onChatRoute) return;
    setTouring(true);
    void navigate({ to: "/assistant", search: (previous) => ({ ...previous, tour: undefined }), replace: true });
  }, [home, navigate, onChatRoute, search.tour]);
  const introShown = useRef(false);
  const pendingStep = useRef<{ readonly step: NextStep; readonly at: number } | undefined>(undefined);
  useEffect(() => {
    // Keep the final recommendations visible in the current visit. Once a
    // panel interrupts a completed intro, it has no eligible step to resume.
    if (search.panel && onboarding.data?.show_intro === false) {
      setIntroOpen(false);
      return;
    }
    if (onboarding.data?.show_intro && home && !search.panel && !touring && !search.tour && !introShown.current) {
      introShown.current = true;
      setIntroOpen(true);
    }
  }, [onboarding.data?.show_intro, home, search.panel, touring, search.tour]);
  function startNextStep(step: NextStep) {
    if (chat.isStreaming) {
      toast.info(translateUi("NyxBot is still replying"), {
        description: "Start this step once the current reply finishes.",
      });
      return;
    }
    if (home) {
      void sendMessage(step.prompt).catch(() => undefined);
      return;
    }
    pendingStep.current = { step, at: Date.now() };
    navigateTo({});
  }
  // Only a step started moments ago follows the navigation home; a later
  // visit home never sends it.
  useEffect(() => {
    const pending = pendingStep.current;
    if (!pending || !home || chat.isStreaming) return;
    pendingStep.current = undefined;
    if (Date.now() - pending.at > 10_000) return;
    void sendMessage(pending.step.prompt).catch(() => undefined);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [home, chat.isStreaming]);

  const conversation = chat.conversation;
  const gallery = conversation?.gallery_skillset ?? conversation?.gallery_skill;
  const templateSlug = gallery?.slug ?? (chat.isLoading && !conversation ? search.template : undefined);
  const template = templateSlug ? { slug: templateSlug, title: () => translateUi("Workflow overview") } : undefined;
  const galleryQueued = gallery?.state === "queued";
  const [cancellingGallery, setCancellingGallery] = useState(false);
  const workflow = conversation?.gallery_skillset ? skillsetWorkflowState(conversation.gallery_skillset.state, chat.session.messages, Boolean(chat.isStreaming || conversation.active_turn)) : undefined;
  const skillsetStatus = workflow === "working" ? translateUi("Working on your workflow…")
    : workflow === "queued" ? translateUi("Workflow queued")
    : workflow === "cancelled" ? translateUi("Workflow cancelled")
    : workflow === "unavailable" ? translateUi("This saved workflow is unavailable. Review Skills before trying again.")
    : workflow === "failed" ? translateUi("Workflow failed. Review the response below before retrying.")
    : workflow === "waiting" ? translateUi("Waiting for your reply") : undefined;
  const launchStatus = skillsetStatus ?? (galleryQueued ? translateUi("Waiting for NyxBot to start the skill…")
    : gallery?.state === "cancelled" ? translateUi("Skill start cancelled.")
    : gallery?.state === "unavailable" ? translateUi("The pinned skill changed before NyxBot could start it.")
    : undefined);

  async function stopGallery() {
    const scope = errorScope;
    setRequestError(undefined);
    setCancellingGallery(true);
    try {
      await chat.stop();
      await chat.refreshHistory();
    } catch {
      setRequestError({ scope, message: "Could not stop NyxBot. Try again shortly." });
    } finally {
      setCancellingGallery(false);
    }
  }
  // Threads carry the agent's handle; its display name lives on the agent list.
  const headerNamed = headerAgent ? withDisplayName(headerAgent, agents.data?.agents) : undefined;
  const agentName = headerNamed ? agentTitle(headerNamed) : "NyxBot";
  const channelPlatform = selectedId ? (conversation?.channel?.platform ?? null) : null;
  useEffect(() => {
    if (!voiceEnabled || restricted || destroyed || channelPlatform) {
      voiceBindingRef.current?.preparation?.close();
      voiceBindingRef.current = null;
      setVoiceBinding(null);
      setVoiceView(null);
    }
  }, [voiceEnabled, restricted, destroyed, channelPlatform]);
  // The home stays until the first message of its new NyxBot thread shows.
  const showHome = home && !chat.isStreaming && !chat.session.messages.length;
  // Open desktops for this thread: a docked column on wide screens, inline
  // above the transcript otherwise. The pill's Machine button shows or hides
  // them per thread.
  const machineConversation = showHome || restricted ? "" : (chat.session.conversationId ?? "");
  const desktops = useConversationDesktops(machineConversation, chat.isStreaming);
  const desktop = useMediaQuery("(min-width: 768px)");
  const wideScreen = useMediaQuery("(min-width: 1024px)");
  const machineHidden = useMachinePaneStore((state) => state.hidden.includes(machineConversation));
  const setMachineHidden = useMachinePaneStore((state) => state.setHidden);
  const machinePercent = useMachinePaneStore((state) => state.percent);
  const setMachinePercent = useMachinePaneStore((state) => state.setPercent);
  const machineOpen = desktops.length > 0 && !machineHidden;
  const machineToggle = desktops.length ? (
    <MachinePaneToggle
      open={machineOpen}
      live={chat.isStreaming && desktops.some((desktop) => desktop.status === "agent")}
      onToggle={() => setMachineHidden(machineConversation, machineOpen)}
    />
  ) : null;
  const agentOverride = agents.data?.agents.find(
    (row) => row.id === headerAgent?.id,
  )?.access_mode_override;
  const accessMode = effectiveAccessMode(
    nyxBotSettings.data?.access_mode,
    agentOverride,
  );
  const canMaintainAgent = selectedAgent?.owner_kind !== "org" || selectedAgent.can_maintain !== false;
  const decisionScope = `${user?.id}:${selectedId ?? "draft"}`;
  const [decisionReveal, setDecisionReveal] = useState({ scope: "", id: "", card: "", revision: 0 });
  const { decisions, consentError, now: decisionNow = Date.now() } = useChatDecisions({
    acknowledgements: chat.acknowledgements.filter((row) => canMaintainAgent || row.kind === "action"),
    approvals: chat.approvals,
    accessMode,
    sharedAgentId: selectedAgent?.share_role ? selectedAgent.id : undefined,
    conversationId: selectedId,
    disabled: showHome || destroyed || !selectedId,
  });
  const pendingMessageIds = new Map(decisions.flatMap((decision) => {
    const id = decisionMessageId(decision);
    return id ? [[id, decision] as const] : [];
  }));
  const linkedDecision = decisions.find((decision) => decision.request.id === search.card)?.id;
  const revealedDecision = decisionReveal.scope === decisionScope && decisionReveal.card === (search.card ?? "") ? decisionReveal.id : undefined;
  const currentVoice =
    voiceView &&
    voiceView.threadId === selectedId &&
    voiceView.actorId === user?.id
      ? voiceView
      : null;
  const voiceMounted = Boolean(
    voiceEnabled &&
    voiceThread === selectedId &&
    voiceBinding?.token === currentVoice?.panelId &&
    !destroyed &&
    !channelPlatform,
  );
  const liveCaptions = currentVoice?.snapshot?.captions ?? [];
  const voiceSession = {
    ...chat.session,
    messages: mergeVoiceCaptions(chat.session.messages, liveCaptions),
  };
  const lastReply = chat.isStreaming
    ? undefined
    : [...chat.session.messages]
        .reverse()
        .find(
          (message) => message.role === "assistant" || message.role === "user",
        );
  // While the window's banner reports the connection, a dropped request is
  // not repeated here; the open chat reloads once the connection returns.
  const connectionDown = useConnectionDown();
  const wasDown = useRef(connectionDown);
  useEffect(() => {
    if (wasDown.current && !connectionDown && selectedId) void chat.refreshHistory();
    wasDown.current = connectionDown;
  }, [connectionDown, selectedId, chat]);
  // Decorative avatar mood from state this page already holds.
  const streamedText = chat.isStreaming
    ? [...chat.session.messages].reverse().find((message) => message.role === "assistant" && message.status === "streaming")?.content
    : undefined;
  const avatarMood = useAgentMood(
    selectedId,
    moodInputFor({
      activeTurn: conversation?.active_turn,
      streaming: chat.isStreaming,
      streamedText,
      pendingOwnerAction:
        decisions.length > 0 ||
        (conversation?.pending_acknowledgements ?? 0) > 0 ||
        chat.acknowledgements.some((row) => row.status === "pending") ||
        chat.approvals.some((row) => pendingChatApproval(row, decisionNow)),
    }),
    settledReplyOf(chat.session.messages),
  );
  usePublishAgentActivity(
    user?.id,
    onChatRoute && !destroyed && conversation?.id === selectedId ? selectedId : undefined,
    conversation?.agent?.id,
    avatarMood,
  );
  const turnError =
    lastReply?.status === "error"
      ? withAssistantTrace(
          lastReply.error ??
            translateUi("NyxBot could not complete this turn. Check which actions completed before trying again."),
          lastReply.turnId ?? null,
        )
      : undefined;
  const dockedError =
    chat.error ??
    consentError?.message ??
    chat.interruption ??
    (requestError?.scope === errorScope ? requestError.message : undefined) ??
    turnError;
  const appLanguage = resolveLanguage(i18n.language) ?? "en";
  const cardPreference = useCardLanguageChoice(user?.id, selectedId);
  const cardLanguage = useMemo(() => {
    if (cardPreference.choice === "app") return appLanguage;
    if (cardPreference.choice !== "auto") return cardPreference.choice;
    return conversationCardLanguage(chat.session.messages, appLanguage);
  }, [appLanguage, cardPreference.choice, chat.session.messages]);
  useCardCatalog(cardLanguage);
  const displayTitle = conversation?.channel?.thread_id
    ? conversationDisplayTitle({ ...conversation, title: chat.session.title })
    : chat.session.title;

  function renderDecision(decision: PendingChatDecision, pinned = false) {
    if (decision.kind === "consent") return <SharedConsentDecision agentId={selectedAgent!.id} request={decision.request} />;
    if (decision.kind === "approval") {
      const approval = decision.request;
      return <ApprovalCard
        block={{
          type: "approval_card", block_id: `nyxagent-approval:${approval.id}`,
          approval_request_id: approval.id, execution_proposal: approval.execution_proposal,
          decision_destination: approval.decision_destination,
          body: `${approval.service_name}: ${approval.summary}`,
          service_slug: approval.service_slug,
          service_name: approval.service_name,
          presentation: approval.presentation ?? undefined,
          agent_key_prefix: approval.agent_key_prefix, approval_mode: approval.approval_mode,
          grant_duration_sec: null, expires_at: approval.expires_at,
          decision: chatApprovalDecision(approval, decisionNow),
          decision_channel: null,
        }}
        serviceName={approval.service_name}
        reviewPath={approval.review_path}
        onRequestAgain={!chat.isStreaming && !destroyed ? () => requestConfirmationAgain(approval.id, "proxy approval") : undefined}
        onDecide={(approved) => chat.decideApproval(approval.id, approved)}
        onExecutionChange={() => void chat.refreshHistory()}
      />;
    }
    const acknowledgement = decision.request;
    if (!canMaintainAgent && acknowledgement.kind !== "action") return null;
    return <ReviewCardTarget selected={search.card === acknowledgement.id}>
      <NyxAgentAcknowledgementCard
        acknowledgement={acknowledgement} accessMode={accessMode}
        deciding={Boolean(chat.decidingAcknowledgement)}
        onRequestAgain={!chat.isStreaming && !destroyed ? () => requestConfirmationAgain(acknowledgement.id, "confirmation") : undefined}
        onDecision={async (choice, acceptReducedScope) => {
          await chat.decideAcknowledgement({ id: acknowledgement.id, choice, acceptReducedScope });
          if (!pinned && selection.current === selectedId &&
            setupIdentityRevision === getAssistantIdentityRevision()) {
            setFocusRequest((value) => value + 1);
          }
        }}
      />
    </ReviewCardTarget>;
  }
  const threadPanels = !showHome ? (
    <ThreadPanels>
      <ThreadHeader
        name={headerAgent ? agentName : "Loading agent…"}
        handle={headerNamed ? agentHandle(headerNamed) : undefined}
        kind={headerAgent?.kind ?? "nyxbot"}
        loading={!headerAgent}
        agentId={headerAgent?.id}
        avatar={headerAgent?.avatar}
        mood={avatarMood}
        destroyed={destroyed}
        channelPlatform={conversation?.platform_thread?.platform ?? channelPlatform}
        sourceChannel={conversation?.channel}
        onOpenDetails={headerAgent ? () => setDetailsAgentId(headerAgent.id) : undefined}
        title={desktop ? chat.session.title : undefined}
        displayTitle={desktop ? displayTitle : undefined}
        titleKey={selectedId}
        onRenameTitle={
          selectedId && !destroyed
            ? (title) => chat.renameConversation(selectedId, title)
            : undefined
        }
        controls={selectedId || machineToggle ? (
          <>
            <CmaSessionIndicator conversationId={machineConversation} />
            {machineToggle}
            {selectedId ? (
              <WorkingContextPanel cardLanguage={cardPreference} conversationId={selectedId} onManageMemory={selectedAgent?.owner_kind === "org" && selectedAgent.can_maintain === false ? undefined : setDetailsAgentId} onReset={() => void chat.refreshHistory()} />
            ) : null}
          </>
        ) : undefined}
      />
      {conversation && !chat.isStreaming && !galleryQueued ? (
        <PendingEventsNote count={conversation.pending_events} agentName={agentName} />
      ) : null}
      {headerAgent?.kind === "nyxbot" ? <NyxAgentRequestLinks
        conversationId={selectedId}
        requests={(agents.data?.agents ?? []).flatMap((agent) => (agent.owner_kind === "org" && agent.can_maintain === false) || agent.can_use === false ? [] : agent.pending_requests ?? [])}
      /> : null}
      {selectedId && !chat.isStreaming ? (
        <WaitingNote items={chat.waiting} agentName={agentName} />
      ) : null}
    </ThreadPanels>
  ) : null;

  const creditAgent = !restricted && !destroyed && !selectedAgent?.share_role && selectedAgent?.owner_kind !== "org"
    ? headerAgent?.id : undefined;
  const credit = useCreditNotice(creditAgent, chat.conversation?.id, chat.conversation?.model, chat.isStreaming);
  if (restricted) return (
    <AssistantShell title={agentName} sidebar={sidebar}>
      <div className="space-y-3 p-4">
        <p role="status">{translateUi("Chat access is restricted.")}</p>
        {restrictedAgentId && <Button variant="outline" onClick={() => setDetailsAgentId(restrictedAgentId)}>{translateUi("Agent details")}</Button>}
      </div>
      <AgentDetailsSheet agentId={openDetailsAgentId} agents={agents.data?.agents ?? []}
        tab={search.details} proposalId={search.proposal} connectionId={search.connection} machineId={search.machine}
        open={Boolean(openDetailsAgentId)} onOpenChange={(next) => {
          if (!next) { setDetailsAgentId(undefined); if (linkedDetails) navigateTo({ agent: restrictedAgentId }); }
        }} onDeleted={() => navigateTo({})} />
    </AssistantShell>
  );
  return (
    <AssistantShell
      resizableContent
      aside={machineOpen && wideScreen ? (
        <MachinePane
          conversationId={machineConversation}
          desktops={desktops}
          turnActive={chat.isStreaming}
        />
      ) : undefined}
      cmaOperations={chat.session.cmaOperations}
      cmaConversationId={chat.session.conversationId}
      asidePercent={machinePercent}
      onAsidePercentChange={setMachinePercent}
      title={showHome ? translateUi("Home") : chat.session.title}
      displayTitle={showHome ? undefined : displayTitle}
      contentTitle={desktop}
      titleKey={selectedId}
      onRenameTitle={renameTitle}
      sidebar={sidebar}
    >
      <ReviewCardNavigation selectionKey={`${user?.id}:${selectedId ?? "draft"}:${search.card ?? ""}`}>
      <CreditContext value={credit.status}>
      <NyxBotHandoffContext value={{
        ownerUserId: user?.id,
        sourceConversationId: selectedId,
        eligible: Boolean(selectedId && nyxAgentTransport.getConversation(selectedId)?.handoff_eligible === true && threadAgent?.kind === "specialist" && !threadAgent.destroyed && nyxBotOf(agents.data?.agents)),
        continue: async (handoff, onAdopt, receiptKey) => {
          const source = selectedId;
          const target = nyxBotOf(agents.data?.agents);
          if (!target) throw new Error(translateUi("NyxBot is unavailable. Refresh your chats and try again."));
          await startNyxBotHandoff(handoff, source, (id) => {
            onAdopt(id);
            if (selection.current === source) void navigate({
              to: "/assistant",
              search: { c: id, ...(search.mock ? { mock: 1 as const } : {}) },
            });
          }, receiptKey, { id: target.id, kind: "nyxbot", name: target.name, destroyed: target.status === "destroyed" });
        },
        open: (id) => navigateTo({ c: id }),
        complete: user && selectedId ? (result) => completePlatformSetup(result, {
          ownerUserId: user.id, identityRevision: setupIdentityRevision, conversationId: selectedId,
        }) : undefined,
        navigate: (href) => {
          const target = new URL(href, window.location.origin);
          if (target.origin !== window.location.origin) return;
          if (target.pathname === "/assistant" && target.searchParams.has("details") && selectedId) target.searchParams.set("c", selectedId);
          if (search.mock) target.searchParams.set("mock", "1");
          void navigate({ href: `${target.pathname}${target.search}` });
        },
      }}>
      <div className="relative flex h-full min-h-0 flex-col">
        {threadPanels}
        <AgentDetailsSheet
          agentId={openDetailsAgentId}
          agents={agents.data?.agents ?? []}
          proposalId={search.proposal}
          connectionId={search.connection} machineId={search.machine}
          tab={search.details}
          open={openDetailsAgentId !== undefined}
          onOpenChange={(open) => {
            if (!open) {
              setDetailsAgentId(undefined);
              // Closing a linked sheet drops its URL state (push, like the
              // account panels, so Back after an explicit close reopens it).
              if (linkedDetails)
                navigateTo({
                  c: search.c,
                  agent: search.agent,
                  draft: search.draft ? true : undefined,
                });
            }
          }}
          onDeleted={() => {
            setDetailsAgentId(undefined);
            navigateTo({});
          }}
        />
        {creating === "agent" ? (
          <NewAgentDialog
            onClose={() => setCreating(undefined)}
            onCreated={(created) => {
              setCreating(undefined);
              navigateTo({ c: created.home_conversation_id });
            }}
          />
        ) : null}
        {creating === "group" ? (
          <NewGroupDialog
            agents={agents.data?.agents ?? []}
            onClose={() => setCreating(undefined)}
            onCreated={(group) => {
              setCreating(undefined);
              navigateTo({ g: group.id });
            }}
          />
        ) : null}
        {introOpen && onboarding.data ? (
          <FirstRunIntro
            open
            suspended={Boolean(search.panel)}
            state={onboarding.data}
            onOpenChange={setIntroOpen}
            onReturnHome={() => setFocusRequest((value) => value + 1)}
            onStart={startNextStep}
            onTour={() => setTouring(true)}
          />
        ) : null}
        {touring ? <GuidedTour onClose={() => setTouring(false)} /> : null}
        {chat.beforeSeq && !showHome ? (
          <Button variant="ghost" onClick={() => void chat.loadOlder()}>{translateUi("Load earlier messages")}</Button>
        ) : null}
        {showHome ? (
          <NyxBotHome
            userName={user?.display_name ?? undefined}
            agents={agents.data?.agents ?? []}
            activityMood={rosterActivityMood}
            agentsLoading={agents.isPending}
            groups={(groups.data ?? []).map((group) =>
              groupWithDisplayNames(group, agents.data?.agents),
            )}
            bottomInset={homeComposerSlot ? 0 : composerHeight}
            composerSlot={setHomeComposerSlot}
            onChat={(agent) => navigateTo({ agent: agent.id })}
            onOpenConversation={(id) => go(id)}
            onOpenGroup={(id) => navigateTo({ g: id })}
            onNewGroup={() => setCreating("group")}
            onNewAgent={() => setCreating("agent")}
            onManageMemory={() => navigateTo({ details: "memory" })}
            nextSteps={onboarding.data?.recommendations}
            suggestionsHidden={onboarding.data?.suggestions_hidden}
            suggestionsPending={hideSuggestions.isPending || showSuggestions.isPending}
            suggestionsError={hideSuggestions.isError ? "hide" : showSuggestions.isError ? "show" : undefined}
            onStartNextStep={startNextStep}
            onHideNextSteps={() => {
              showSuggestions.reset();
              hideSuggestions.mutate();
            }}
            onShowNextSteps={() => {
              hideSuggestions.reset();
              showSuggestions.mutate();
            }}
            onNavigate={(to) => void navigate({ to })}
          />
        ) : chat.isLoading && !chat.session.messages.length && !template ? (
          <div className="flex flex-1 items-center justify-center text-14 text-text-tertiary">{translateUi("Loading conversation...")}</div>
        ) : (
          <CardLanguageContext.Provider value={cardLanguage}>
          <AssistantLinkModalHost>
            {machineOpen && !wideScreen ? (
              <ConversationMachineDesktops
                conversationId={machineConversation}
                desktops={desktops}
                turnActive={chat.isStreaming}
              />
            ) : null}
            <ReplyAvatarContext value={headerAgent ? <AgentAvatar agent={headerAgent} size="md" /> : null}>
            <NyxAgentThreadMessageList
              session={voiceSession}
              footer={user && selectedId && onChatRoute && !restricted && !destroyed &&
                !selectedAgent?.share_role && conversation?.id === selectedId &&
                workspaceSetupEnabled(user, conversation) ? (
                  <Suspense fallback={null}>
                    <WorkspaceProposals key={`${setupIdentityRevision}:${selectedId}`}
                      owner={user.id} conversation={selectedId} revision={setupIdentityRevision} />
                  </Suspense>
                ) : undefined}
              introduction={template ? (
                <div className="space-y-3">
                  {selectedId && <PinnedSkillsetOverview key={`${selectedId}:${template.slug}`} template={template} conversationId={selectedId} />}
                  {launchStatus ? (
                    <div className="flex flex-wrap items-center gap-3">
                      <p role="status" className="type-body text-muted-foreground">{launchStatus}</p>
                      {galleryQueued ? (
                        <Button type="button" variant="outline" size="sm" disabled={cancellingGallery}
                          onClick={() => void stopGallery()}>{translateUi("Cancel skill start")}</Button>
                      ) : null}
                    </div>
                  ) : null}
                </div>
              ) : undefined}
              renderMessage={(message) => {
                if (message.voiceGroup) return (
                  <NyxAgentAssistantEntry
                    message={message}
                    conversationId={chat.session.conversationId}
                    retry={retryFailedMessage}
                    checkRecovery={checkFailedMessage}
                    selectedDecisionId={search.card}
                    contentOverride={
                      <VoiceMessageGroupContent
                        message={message}
                        liveCaptions={liveCaptions}
                        playbackMs={currentVoice?.activity?.playbackMs ?? 0}
                      />
                    }
                  />
                );
                const caption = liveCaptions.find(
                  (item) => item.id === message.id,
                );
                if (caption)
                  return (
                    <VoiceCaptionText
                      caption={caption}
                      playbackMs={currentVoice?.activity?.playbackMs ?? 0}
                    />
                  );
                if (message.continuation_of)
                  return (
                    <p
                      role="status"
                      className="ml-[30px] px-[7px] text-13 text-muted-foreground"
                    >{translateUi("Continuing after your decision")}</p>
                  );
                if (message.role === "event")
                  return <NyxBotEventNotice message={message} />;
                if (message.role === "orchestrator") {
                  return <NyxBotOrchestratorMessage message={message} nyxbot={nyxBotOf(agents.data?.agents)} />;
                }
                const via =
                  message.role === "user"
                    ? (message.via ?? channelPlatform)
                    : null;
                if (via) {
                  return <ChannelUserEntry message={message} platform={via} />;
                }
                if (message.role === "assistant") {
                  return (
                    <NyxAgentAssistantEntry
                      selectedDecisionId={search.card}
                      message={
                        turnError && message.id === lastReply?.id
                          ? {
                              ...message,
                              error: undefined,
                              errorDetail: undefined,
                            }
                          : message
                      }
                      conversationId={chat.session.conversationId}
                      retry={retryFailedMessage}
                      checkRecovery={checkFailedMessage}
                    />
                  );
                }
                const pending = pendingMessageIds.get(message.id);
                if (pending) return <p className="ml-[30px] flex min-w-0 items-baseline gap-x-2 type-secondary text-muted-foreground">
                  <span className="min-w-0 truncate" title={message.content}>{translateUi("Waiting for your decision")} · {message.content}</span>
                  <button type="button" className="shrink-0 type-action-link underline" aria-label={translateUi("Review decision: {{summary}}", { summary: message.content })} onClick={() => setDecisionReveal((previous) => ({ scope: decisionScope, id: pending.id, card: search.card ?? "", revision: previous.revision + 1 }))}>{translateUi("Review")}</button>
                </p>;
                const approval = chat.approvals.find(
                  (row) => message.id === `nyxagent-approval:${row.id}`,
                );
                if (approval) {
                  return <div className="ml-[30px]">{renderDecision({ id: `approval:${approval.id}`, kind: "approval", request: approval })}</div>;
                }
                const acknowledgement = chat.acknowledgements.find(
                  (row) => message.id === `nyxagent-acknowledgement:${row.id}`,
                );
                if (!acknowledgement) return undefined;
                return renderDecision({ id: `acknowledgement:${acknowledgement.id}`, kind: "acknowledgement", request: acknowledgement });
              }}
              // Everything renderMessage reads besides the message itself.
              projectionVersion={[
                `top-error:${turnError ? lastReply?.id : ""}`,
                `card:${search.card ?? ""}`,
                `deciding:${chat.decidingAcknowledgement ?? ""}`,
                `channel:${channelPlatform ?? ""}`,
                `mode:${accessMode}`,
                ...decisions.map((decision) => `pinned:${decision.id}`),
                `voice:${voiceDeliveryRevision(liveCaptions, currentVoice?.activity.playbackMs ?? 0)}`,
                ...chat.acknowledgements.map(
                  (row) => `${row.id}:${row.status}`,
                ),
                ...chat.approvals.map((row) => `approval:${row.id}:${row.status ?? "pending"}:${chatApprovalDecision(row, decisionNow) ?? "pending"}:${row.decision_destination ?? ""}:${row.execution_proposal?.state ?? ""}:${row.expires_at}:${row.presentation?.operation ?? ""}:${row.presentation?.target ?? ""}:${row.presentation?.raw_request ?? ""}:${row.presentation?.agent_note ?? ""}`),
              ].join(",")}
              bottomInset={composerHeight}
              // A linked review card may sit outside the mounted window.
              // A settled decision is folded into its reply's turn summary.
              focusMessageId={
                search.card && !linkedDecision
                  ? (chat.session.messages.find((message) =>
                      message.decisions?.some((row) => row.id === search.card),
                    )?.id ?? `nyxagent-acknowledgement:${search.card}`)
                  : chat.runMessageId
              }
              emptyDescription={
                headerAgent?.kind === "specialist"
                  ? translateUi("Talk to {{value1}} directly. It handles your request itself, remembers across its threads, and tells you if it needs access you have not granted.", { value1: agentName })
                  : "See your connected services, connect a new one, " +
                    "set up a channel bot, or check approvals."
              }
            />
            </ReplyAvatarContext>
          </AssistantLinkModalHost>
          </CardLanguageContext.Provider>
        )}
        {voiceEnabled && !destroyed && !channelPlatform && <Dialog open={voiceSettingsOpen} onOpenChange={setVoiceSettingsOpen}>
          <DialogContent className="max-h-[85vh] overflow-y-auto sm:max-w-xl" aria-describedby={undefined}>
            <DialogTitle className="sr-only">{translateUi("Voice settings")}</DialogTitle>
            <VoicePanel key={`${user?.id}:voice-settings:${selectedId ?? "draft"}`} threadId={selectedId ?? ""}
              settingsOnly savedPreferences={nyxBotSettings.data?.voice}
              preferencesReady={!nyxBotSettings.isPending && !nyxBotSettings.isFetching}
              preferencesError={nyxBotSettings.isError} onRetryPreferences={() => nyxBotSettings.refetch()}
              onClose={() => setVoiceSettingsOpen(false)} />
          </DialogContent>
        </Dialog>}
        {(() => {
          const inlineHome = Boolean(showHome && homeComposerSlot);
          const dock = (
        <div ref={setComposerElement} data-composer-dock="" data-composer-inline={inlineHome ? "" : undefined} data-tour="composer" className={inlineHome ? "relative z-10 flex flex-col" : "absolute inset-x-0 bottom-0 z-10 flex max-h-[75%] flex-col"}>
          {/* Failures sit with the composer, where the next attempt starts. */}
          <AssistantErrorNotice
            docked
            onRetry={selectedId && chat.error ? () => void chat.refreshHistory() : undefined}
            message={connectionDown && dockedError?.startsWith("Connection interrupted") ? undefined : dockedError}
          />
          <CardLanguageContext.Provider value={cardLanguage}>
          <AssistantLinkModalHost>
            <DecisionStack key={decisionScope}
              items={decisions.map((decision) => ({ id: decision.id, content: renderDecision(decision, true) }))}
              selectedId={revealedDecision ?? linkedDecision}
              revealKey={revealedDecision ? `${revealedDecision}:${decisionReveal.revision}` : linkedDecision}
              onEmptyFocus={() => setFocusRequest((value) => value + 1)}
            />
          </AssistantLinkModalHost>
          </CardLanguageContext.Provider>
          <TallComposerContext value={inlineHome}>
          <ThreadComposer
            emptyChat={!home && !chat.isLoading && !chat.session.messages.length}
            creditAgent={selectedId ? undefined : creditAgent}
            agentId={headerAgent?.id}
            onVoiceSettings={voiceEnabled && !destroyed && !channelPlatform ? openVoiceSettings : undefined}
            onVoicePrepare={prepareVoice}
            voiceControls={
              voiceEnabled &&
              voiceThread &&
              voiceThread === selectedId &&
              !destroyed &&
              !channelPlatform && (
                <div ref={voicePanelRef} className="pb-2">
                  <VoicePanel
                    key={voiceBinding!.token}
                    agent={headerAgent}
                    panelId={voiceBinding!.token}
                    preparation={voiceBinding!.preparation}
                    settingsRequest={voiceBinding!.settingsRequest}
                    preferencesReady={
                      !nyxBotSettings.isPending && !nyxBotSettings.isFetching
                    }
                    preferencesError={nyxBotSettings.isError}
                    onRetryPreferences={() => nyxBotSettings.refetch()}
                    threadId={voiceThread}
                    savedPreferences={nyxBotSettings.data?.voice}
                    onViewChange={receiveVoiceView}
                    onClose={() => {
                      setVoiceThread(undefined);
                      setFocusRequest((n) => n + 1);
                    }}
                  />
                </div>
              )
            }
            conversation={chat.conversation}
            agentModel={selectedAgent?.model}
            agentReasoningEffort={selectedAgent?.reasoning_effort}
            voiceActive={voiceMounted && currentVoice?.active}
            voiceActivity={voiceMounted ? currentVoice?.activity : undefined}
            key={`${user?.id}:${selectedId ?? headerAgent?.id ?? "draft"}`}
            onVoice={voiceEnabled && !destroyed && !channelPlatform ? startVoice : undefined}
            scope={composerScope}
            active={chat.isStreaming}
            sending={chat.isStreaming}
            disabled={destroyed || galleryQueued || Boolean(template && !conversation)}
            ownerUserId={user?.id ?? null}
            draftKey={
              selectedId
                ? `conv:${selectedId}`
                : headerAgent?.kind === "specialist"
                    ? `screen:nyxagent:agent:${headerAgent.id}`
                    : "screen:nyxagent:assistant"
            }
            focusRequest={focusRequest}
            agentOverride={agentOverride}
            placeholder={inlineHome ? translateUi("Ask NyxBot to get something done") : translateUi("Message {{value1}}", { value1: agentName })}
            onSend={sendMessage}
            onStop={stopMessage}
          />
          </TallComposerContext>
        </div>
          );
          return inlineHome && homeComposerSlot ? createPortal(dock, homeComposerSlot) : dock;
        })()}
      </div>
      </NyxBotHandoffContext>
      </CreditContext>
      </ReviewCardNavigation>
    </AssistantShell>
  );
}
