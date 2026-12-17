import { savedLiveReply } from "./assistantLiveRow";
import { localizedError } from "../../i18n/localizedError";
import { useLocalizedState } from "../../i18n/useLocalizedState";
import { translateApp } from "../../i18n/appTranslation";
import {
  retryAgentRead,
  agentReadRetryDelay,
} from "../../lib/api/agentReadRetry";
import {
  historyErrorMessage,
  HISTORY_UNSUPPORTED,
  HISTORY_UNAVAILABLE,
} from "./assistantHistoryCompat";
import { withAssistantHistoryDeadline } from "./assistantHistoryRequest";
import { useCallback, useEffect, useRef, useState } from "react";
import { AppState } from "react-native";
import { useIsFocused } from "@react-navigation/native";
import NetInfo from "@react-native-community/netinfo";
import { useQuery } from "@tanstack/react-query";
import { assistantApi, streamAssistantTurn } from "../../lib/api/assistantApi";
import { agentsApi } from "../../lib/api/agentsApi";
import { isAgentAccessRefusal } from "../agents/agentAccess";
import { ApiError } from "../../lib/api/ApiError";
import { createIdempotencyKey } from "../../lib/api/idempotency";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import { resolveChatAgentId } from "./assistantAgentContext";
import type { AssistantTurnPerformance } from "./assistantTurnPerformance";
import { useAssistantLiveRefresh } from "./useAssistantLiveRefresh";
import { recoveryReason, storedError } from "./assistantTurnPresentation";
import { settledInterruptedTurn } from "./interruptedTurn";
import {
  assistantTurnBody,
  restoreRefusedAssistantSend,
  isAttachmentBindRefusal,
} from "./assistantTurnRequest";
import type { AssistantUploadedMessage } from "./AssistantUploadSession";
import {
  acknowledgementForConversation,
  selectAssistantHistoryTarget,
} from "./assistantHistoryTarget";
import {
  applyAssistantCheckpoint,
  applyAssistantEvent,
  emptyLiveReply,
  type AssistantLiveReply,
} from "./assistantStream";
import {
  continuationText,
  mergeAssistantHistory,
  needsClientContinuation,
} from "./assistantState";
import type {
  AssistantAcknowledgement,
  AssistantAttachment,
  AssistantConversation,
  AssistantHistory,
  AssistantMessage,
} from "./assistantTypes";

export function useAssistant(
  initialId?: string,
  routeAgentId?: string,
  onConversationAdopted?: (id: string) => void,
  initialAcknowledgementId?: string,
) {
  const focused = useIsFocused();
  const [conversationId, setConversationId] = useState(initialId);
  const [conversations, setConversations] = useState<AssistantConversation[]>(
    [],
  );
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [indexedAgentId, setIndexedAgentId] = useState<string>();
  const [deniedThread, setDeniedThread] = useState<string>();
  const [history, setHistory] = useState<AssistantHistory>();
  const [live, setLive] = useState<AssistantLiveReply>();
  const [inputText, setInputText] = useState<string>();
  const [inputAttachments, setInputAttachments] = useState<
    AssistantAttachment[]
  >([]);
  const [sending, setSending] = useState(false);
  const [loading, setLoading] = useState(false);
  const [loadingOlder, setLoadingOlder] = useState(false);
  const [loadingIndex, setLoadingIndex] = useState(false);
  const [deciding, setDeciding] = useState<string>();
  const [mutating, setMutating] = useState(false);
  const [error, setError] = useLocalizedState<string>();
  const [interruption, setInterruption] = useState<{
    conversationId?: string;
    turnId?: string;
  }>();
  const [recoveryRequired, setRecoveryRequired] = useState(false);
  const [online, setOnline] = useState(true);
  const connected = useRef(true);
  const streamReader = useRef<AbortController | undefined>(undefined);
  const wakeReader = useRef<(() => void) | undefined>(undefined);
  const [foreground, setForeground] = useState(
    AppState.currentState === "active",
  );
  const selected = useRef(initialId);
  const historyTarget = useRef(
    selectAssistantHistoryTarget(
      undefined,
      initialId,
      initialAcknowledgementId,
    ),
  );
  const latestHistory = useRef<AssistantHistory | undefined>(undefined);
  const mounted = useRef(true);
  const epoch = useRef(0);
  const historySequence = useRef(0);
  const historyRequest = useRef<
    | {
        id: string;
        beforeSeq?: number;
        sequence: number;
        controller: AbortController;
        promise: Promise<AssistantHistory | undefined>;
      }
    | undefined
  >(undefined);
  const reopenSequence = useRef(0);
  const recoverSequence = useRef(0);
  const indexSequence = useRef(0);
  const cancelStream = useRef<((outcome?: "cancelled" | "error") => void) | undefined>(undefined);
  const streamHistory = useRef<((page: AssistantHistory) => void) | undefined>(undefined);
  const sendLock = useRef(false);
  const sendOperation = useRef<{ stopAccepted?: boolean } | undefined>(undefined);
  const decisionLock = useRef(false);
  const approvalKeys = useRef(new Map<string, string>());
  const authEpoch = getAuthEpoch();
  const accountEpoch = useRef(authEpoch);
  const lastDecision = useRef(0);
  const consumedRetries = useRef(new Set<string>());
  const previousAgent = useRef(routeAgentId);
  const previousAcknowledgement = useRef(initialAcknowledgementId);
  const adopt = useRef(onConversationAdopted);
  adopt.current = onConversationAdopted;
  const continuations = useRef(new Map<string, AssistantAcknowledgement[]>());
  const active = focused && foreground && online;
  const activeRef = useRef(active);
  activeRef.current = active;
  const agents = useQuery({
    queryKey: ["workspace", "agents", "list"],
    queryFn: ({ signal }) => agentsApi.list(signal),
    enabled: active,
    retry: (count, error) => activeRef.current && retryAgentRead(count, error),
    retryDelay: agentReadRetryDelay,
    staleTime: 15_000,
  });
  const agentId = resolveChatAgentId(
    agents.data?.agents,
    history?.conversation.agent?.id,
    routeAgentId,
  );
  const agent = agents.data?.agents.find((item) => item.id === agentId);
  const deniedUse = agent?.can_use === false;
  const restricted = deniedUse || (!!conversationId && deniedThread === conversationId);
  const refreshAgents = useRef(agents.refetch);
  refreshAgents.current = agents.refetch;
  const indexOwner = useRef(agentId);
  indexOwner.current = agentId;
  const updateHistory = useCallback((value: AssistantHistory | undefined) => {
    latestHistory.current = value;
    setHistory(value);
  }, []);
  const cancelHistory = useCallback(() => {
    historySequence.current += 1;
    historyRequest.current?.controller.abort();
    historyRequest.current = undefined;
  }, []);

  useEffect(() => {
    if (authEpoch !== accountEpoch.current) {
      cancelHistory();
      cancelStream.current?.();
    }
  }, [authEpoch, cancelHistory]);

  const refreshIndex = useCallback(
    async (cursor?: string) => {
      // A late refresh from the previous agent must not invalidate the new index.
      if (!agentId || indexOwner.current !== agentId) return;
      const sequence = ++indexSequence.current;
      if (mounted.current) setLoadingIndex(true);
      try {
        const page = await assistantApi.list(cursor, agentId);
        if (
          !mounted.current ||
          sequence !== indexSequence.current ||
          indexOwner.current !== agentId
        )
          return;
        setConversations((previous) => {
          const merged = new Map(
            (cursor ? previous : []).map((row) => [row.id, row]),
          );
          for (const row of page.conversations) merged.set(row.id, row);
          return [...merged.values()].sort((a, b) =>
            b.last_message_at.localeCompare(a.last_message_at),
          );
        });
        setNextCursor(page.next_cursor);
        setIndexedAgentId(agentId);
      } finally {
        if (mounted.current && sequence === indexSequence.current)
          setLoadingIndex(false);
      }
    },
    [agentId],
  );
  useEffect(() => {
    indexSequence.current += 1;
    setConversations([]);
    setNextCursor(null);
    setIndexedAgentId(undefined);
    setLoadingIndex(false);
  }, [agentId]);

  const refreshHistory = useCallback(
    (id: string, beforeSeq?: number, replace = false): Promise<AssistantHistory | undefined> => {
      if (
        !mounted.current ||
        !activeRef.current ||
        id !== selected.current ||
        accountEpoch.current !== getAuthEpoch()
      )
        return Promise.resolve(undefined);
      const pending = historyRequest.current;
      // Foreground recovery and selection can request the same initial page in
      // one commit. Share it; explicit Retry/reopen must replace a stuck read.
      if (
        !replace &&
        pending?.id === id &&
        pending.beforeSeq === beforeSeq &&
        pending.sequence === historySequence.current
      )
        return pending.promise;

      if (!beforeSeq && pending?.id === id && pending.beforeSeq) {
        return pending.promise.catch(() => undefined).then(() =>
          refreshHistory(id, undefined, replace),
        );
      }

      cancelHistory();
      const sequence = historySequence.current;
      const localEpoch = epoch.current;
      const controller = new AbortController();
      const current = () =>
        mounted.current &&
        activeRef.current &&
        selected.current === id &&
        epoch.current === localEpoch &&
        accountEpoch.current === getAuthEpoch() &&
        sequence === historySequence.current;
      const promise = withAssistantHistoryDeadline(controller, () =>
        assistantApi.history(
          id,
          beforeSeq,
          controller.signal,
          acknowledgementForConversation(historyTarget.current, id),
        ),
      )
        .then((page) => {
          if (!current()) return undefined;
          const merged = mergeAssistantHistory(
            latestHistory.current,
            page,
            !!beforeSeq,
          );
          setDeniedThread(undefined);
          updateHistory(merged);
          setRecoveryRequired(false);
          if (!beforeSeq) streamHistory.current?.(page);
          return merged;
        })
        .catch((cause: unknown) => {
          if (!current()) return undefined;
          if (isAgentAccessRefusal(cause)) {
            setDeniedThread(id);
            updateHistory(undefined);
            cancelStream.current?.("error");
            setLive(undefined);
            void refreshAgents.current();
          }
          // A live invalidation may replace the initial load and own its only
          // remaining read. Its subscriber intentionally ignores refresh errors,
          // so keep the empty conversation's recovery action reachable here.
          if (latestHistory.current?.conversation.id !== id)
            setError(() => (errorMessage(cause)));
          throw cause;
        })
        .finally(() => {
          if (!current()) return;
          historyRequest.current = undefined;
          // Every successful or failed current read can settle an interrupted
          // initial load, including manual recovery and live invalidations.
          setLoading(false);
        });
      historyRequest.current = { id, beforeSeq, sequence, controller, promise };
      return promise;
    },
    [cancelHistory, updateHistory],
  );

  const openConversation = useCallback(
    (id?: string, acknowledgementId?: string) => {
      const operation = ++reopenSequence.current;
      historyTarget.current = selectAssistantHistoryTarget(
        historyTarget.current,
        id,
        acknowledgementId,
      );
      if (id && id === selected.current) {
        // React does not rerun the selected-id effect for the same saved chat.
        // Keep its rows and live subscription while explicitly refreshing it.
        const localEpoch = epoch.current;
        setError(undefined);
        setLoading(true);
        void refreshHistory(id, undefined, true).catch((cause) => {
          if (
            mounted.current &&
            selected.current === id &&
            epoch.current === localEpoch &&
            reopenSequence.current === operation
          )
            setError(() => (errorMessage(cause)));
        });
        return;
      }
      epoch.current += 1;
      cancelHistory();
      cancelStream.current?.();
      selected.current = id;
      setDeniedThread(undefined);
      setConversationId(id);
      updateHistory(undefined);
      setLive(undefined);
      setInterruption(undefined);
      setInputText(undefined);
      setInputAttachments([]);
      setError(undefined);
      setDeciding(undefined);
      setRecoveryRequired(false);
      setLoading(!!id);
      setLoadingOlder(false);
    },
    [cancelHistory, refreshHistory, updateHistory],
  );

  useEffect(() => {
    const agentChanged = previousAgent.current !== routeAgentId;
    const acknowledgementChanged =
      previousAcknowledgement.current !== initialAcknowledgementId;
    previousAgent.current = routeAgentId;
    previousAcknowledgement.current = initialAcknowledgementId;
    if (
      agentChanged ||
      initialId !== selected.current ||
      acknowledgementChanged
    )
      openConversation(initialId, initialAcknowledgementId);
  }, [initialId, routeAgentId, initialAcknowledgementId, openConversation]);

  const recover = useCallback(async () => {
    if (!activeRef.current || accountEpoch.current !== getAuthEpoch()) return;
    const recovery = ++recoverSequence.current;
    setError(undefined);
    const id = selected.current;
    const localEpoch = epoch.current;
    const operation = reopenSequence.current;
    const current = () =>
      mounted.current &&
      activeRef.current &&
      accountEpoch.current === getAuthEpoch() &&
      selected.current === id &&
      epoch.current === localEpoch &&
      reopenSequence.current === operation &&
      recoverSequence.current === recovery;
    try {
      if (id) {
        setLoading(
          (blocking) =>
            blocking || latestHistory.current?.conversation.id !== id,
        );
        await refreshHistory(id, undefined, true);
      }
      if (current()) await refreshIndex();
    } catch (cause) {
      if (current()) setError(() => (errorMessage(cause)));
    }
  }, [refreshHistory, refreshIndex]);

  useEffect(() => {
    mounted.current = true;
    const subscription = AppState.addEventListener("change", (state) =>
      setForeground(state === "active"),
    );
    const unsubscribe = NetInfo.addEventListener((state) => {
      connected.current = state.isConnected !== false && state.isInternetReachable !== false;
      if (connected.current) wakeReader.current?.();
      else streamReader.current?.abort();
      setOnline(connected.current);
    });
    return () => {
      mounted.current = false;
      epoch.current += 1;
      cancelHistory();
      cancelStream.current?.();
      subscription.remove();
      unsubscribe();
    };
  }, [cancelHistory]);

  useEffect(() => {
    if (!active || deniedUse) {
      cancelHistory();
      if (deniedUse || !focused || !foreground)
        cancelStream.current?.(deniedUse ? "error" : "cancelled");
      return;
    }
    void recover();
  }, [active, deniedUse, focused, foreground, recover, cancelHistory]);

  useEffect(() => {
    // Refocusing can rerun this with the previous chat in the same commit that
    // openConversation leaves it; loading that stale chat would strand `loading`.
    if (deniedUse || !conversationId || !active || selected.current !== conversationId)
      return;
    let current = true;
    const operation = ++reopenSequence.current;
    const localEpoch = epoch.current;
    // iOS microphone permission briefly makes the app inactive. Returning to
    // already loaded history is a refresh, not a new selection: blocking the
    // composer here would discard its in-flight dictation and error feedback.
    // Preserve an initial load or explicit reopen interrupted by that transition.
    setLoading(
      (blocking) =>
        blocking || latestHistory.current?.conversation.id !== conversationId,
    );
    void refreshHistory(conversationId).catch((cause) => {
      if (
        current &&
        mounted.current &&
        selected.current === conversationId &&
        epoch.current === localEpoch &&
        reopenSequence.current === operation
      )
        setError(() => (errorMessage(cause)));
    });
    return () => {
      current = false;
    };
  }, [conversationId, active, deniedUse, refreshHistory]);

  const interruptedSettlement =
    interruption?.conversationId === conversationId
      ? settledInterruptedTurn(history, interruption?.turnId)
      : undefined;
  const unresolvedInterruption = !!interruption && !interruptedSettlement;
  const interruptionError =
    interruptedSettlement?.error_code === "turn_lost"
      ? storedError("turn_lost")
      : unresolvedInterruption
        ? translateApp(
            "Connection interrupted. The assistant may still be working. Refresh or open its history before sending again.",
          )
        : undefined;
  const awaitingReplyHistory = Boolean(live?.terminal && live.conversationId === conversationId &&
    live.turnId && !savedLiveReply(history?.messages ?? [], live));
  const needsPolling =
    awaitingReplyHistory ||
    unresolvedInterruption ||
    !!history?.conversation.active_turn ||
    !!history?.acknowledgements.some((row) => row.status === "pending") ||
    !!history?.approvals.length ||
    !!history?.waiting.length ||
    sending;
  useEffect(() => {
    if (restricted || !active || !conversationId || !needsPolling || loadingOlder) return;
    let polling = false;
    const interval = setInterval(() => {
      if (polling) return;
      polling = true;
      void refreshHistory(conversationId)
        .catch(() => undefined)
        .finally(() => {
          polling = false;
        });
    }, 2000);
    return () => clearInterval(interval);
  }, [active, restricted, conversationId, needsPolling, loadingOlder, refreshHistory]);

  // A server invalidation can describe a change newer than an in-flight GET.
  // Only ordinary initial reads/polls may share that earlier snapshot.
  const refreshLiveHistory = useCallback(
    (id: string) => refreshHistory(id, undefined, true),
    [refreshHistory],
  );
  useAssistantLiveRefresh(
    active && !restricted,
    conversationId,
    loadingOlder || needsPolling,
    refreshLiveHistory,
  );

  const send = useCallback(
    async (
      text: string,
      retryOf?: string,
      uploads?: AssistantUploadedMessage,
      acknowledgementId?: string,
      model?: string,
      sample?: AssistantTurnPerformance,
    ) => {
      if (sendLock.current) throw localizedError("A message is already being sent.");
      if (!activeRef.current) throw localizedError("Reconnect to send a message.");
      if (restricted) throw localizedError("Chat access is restricted.");
      if (recoveryRequired)
        throw localizedError("Refresh or open the saved chat before sending again.");
      if (
        uploads &&
        selected.current &&
        uploads.conversationId !== selected.current
      )
        throw localizedError("These files belong to a different chat. Choose them again here.");
      if (uploads && retryOf)
        throw localizedError("Retry uses the original message's attachments.");
      if (selected.current && !latestHistory.current)
        throw localizedError("Wait for this chat's saved history to load.");
      if (latestHistory.current?.conversation.active_turn)
        throw localizedError("The assistant is still working. Stop it or wait for completion.");
      if (latestHistory.current?.conversation.agent?.destroyed)
        throw localizedError("This agent was destroyed. Its conversation is read-only.");
      if (
        !selected.current &&
        (!agent || agent.can_use !== true || agent.status === "destroyed")
      )
        throw localizedError("Select an available agent before starting a chat.");
      // Local validation must refuse before detaching any optimistic message.
      assistantTurnBody({
        conversationId: selected.current ?? uploads?.conversationId,
        agentId,
        model,
        text,
        retryOf,
        acknowledgementId,
        attachmentIds: uploads?.attachmentIds,
      });
      const localEpoch = epoch.current;
      const operation: NonNullable<typeof sendOperation.current> = {};
      const controller = new AbortController();
      const cancel = (outcome: "cancelled" | "error" = "cancelled") => {
        sample?.finish(outcome);
        controller.abort();
      };
      cancelHistory();
      setLoading(false);
      cancelStream.current = cancel;
      sendOperation.current = operation;
      sendLock.current = true;
      setSending(true);
      setInterruption(undefined);
      setError(undefined);
      setInputText(text);
      setInputAttachments(uploads?.attachments ?? []);
      let id = selected.current ?? uploads?.conversationId;
      let reply: AssistantLiveReply = {
        ...emptyLiveReply(),
        localReplyKey: createIdempotencyKey("assistant-reply", id ?? agentId ?? "draft"),
      };
      if (id) reply.conversationId = id;
      setLive(reply);
      let keepDraft = false;
      let admitted = false;
      const adoptKnownDraft = () => {
        if (!id || !mounted.current || epoch.current !== localEpoch) return;
        selected.current = id;
        setConversationId(id);
        adopt.current?.(id);
      };
      let settled = false;
      const refreshGap = () => {
        if (id) void refreshHistory(id, undefined, true).catch(() => undefined);
      };
      // Apply polls and gap reads to the same state the next SSE callback will use.
      streamHistory.current = (page) => {
        if (controller.signal.aborted || epoch.current !== localEpoch ||
            page.conversation.id !== id || reply.terminal) return;
        const turn = page.conversation.active_turn;
        if (turn && reply.turnId && turn.turn_id !== reply.turnId) {
          settled = true;
          setLive(undefined);
          cancel();
          return;
        }
        const saved = !turn && savedLiveReply(page.messages, reply);
        if (saved) {
          // The accepted Stop leaves this reader in charge of its terminal
          // event, even when the saved reply becomes visible first.
          if (operation.stopAccepted) return;
          settled = true;
          sample?.finish(saved.status === "completed" ? "completed" : saved.error_code === "cancelled" ? "cancelled" : "error");
          controller.abort();
          return;
        }
        const restored = applyAssistantCheckpoint(reply, turn);
        if (restored === reply) return;
        reply = restored;
        setLive(reply);
        if (reply.recovery) refreshGap();
      };
      try {
        await streamAssistantTurn(
          {
            conversationId: id,
            agentId,
            model,
            text,
            retryOf,
            acknowledgementId,
            attachmentIds: uploads?.attachmentIds,
          },
          (event) => {
            if (!mounted.current || epoch.current !== localEpoch || controller.signal.aborted ||
                accountEpoch.current !== getAuthEpoch()) return;
            const previous = reply;
            reply = applyAssistantEvent(reply, event);
            if (reply === previous) return;
            if (event.event === "turn.status") {
              id = event.conversation_id;
              selected.current = id;
              setConversationId(id);
              adopt.current?.(id);
            } else if (!reply.conversationId) {
              throw localizedError("Assistant did not identify the conversation.");
            }
            if (!previous.recovery && reply.recovery) refreshGap();
            sample?.observe(event, reply);
            setLive(reply);
          },
          controller,
          (responseId, turnId) => {
            if (controller.signal.aborted || epoch.current !== localEpoch ||
                accountEpoch.current !== getAuthEpoch()) return;
            cancelHistory();
            setLoading(false);
            admitted = true;
            sample?.admitted();
            if (turnId) reply = { ...reply, turnId };
            if (!id && responseId) {
              id = responseId;
              reply = { ...reply, conversationId: id };
            }
            // The server has already claimed the files, even if SSE fails later.
            adoptKnownDraft();
          },
          sample ? () => sample.finish("timeout") : undefined,
          {
            position: (turn) => {
              if (!id || !mounted.current || epoch.current !== localEpoch || settled ||
                  controller.signal.aborted || accountEpoch.current !== getAuthEpoch() ||
                  reply.terminal || (reply.turnId && reply.turnId !== turn)) return undefined;
              return { conversation: id, cursor: reply.recovery ? null : reply.cursor };
            },
            refresh: async () => id && refreshHistory(id, undefined, true),
            onReader: (attempt) => {
              if (sendOperation.current !== operation) return;
              streamReader.current = attempt;
              if (!connected.current) attempt?.abort();
            },
            waitForConnection: async (signal) => {
              if (connected.current || signal.aborted) return;
              await new Promise<void>((resolve, reject) => {
                function finish() {
                  clearTimeout(timer);
                  signal.removeEventListener("abort", finish);
                  if (wakeReader.current === finish) wakeReader.current = undefined;
                  if (connected.current || signal.aborted) resolve();
                  else reject(localizedError("The connection was interrupted. Refresh history before sending again."));
                }
                const timer = setTimeout(finish, 30_000);
                wakeReader.current = finish;
                signal.addEventListener("abort", finish, { once: true });
              });
            },
          },
        );
      } catch (cause) {
        if (settled) return true;
        sample?.finish("error");
        if (mounted.current && epoch.current === localEpoch) {
          if (isAgentAccessRefusal(cause)) void refreshAgents.current();
          // An explicit pre-admission client error can safely leave its text editable.
          const refused =
            cause instanceof ApiError &&
            restoreRefusedAssistantSend(cause, admitted);
          keepDraft = refused;
          if (!refused) adoptKnownDraft();
          setRecoveryRequired(!refused);
          if (refused) {
            if (uploads?.attachmentIds.length && isAttachmentBindRefusal(cause))
              throw cause;
            setError(() => (errorMessage(cause)));
          } else {
            // Keep this separate from request errors: final refresh, live
            // invalidation and foreground recovery can prove settlement later.
            setInterruption({ conversationId: id, turnId: reply.turnId });
          }
        }
      } finally {
        if (cancelStream.current === cancel) {
          cancelStream.current = undefined;
          streamHistory.current = undefined;
        }
        if (sendOperation.current === operation) sendLock.current = false;
        try {
          if (mounted.current && epoch.current === localEpoch) {
            if (!settled && id && selected.current === id)
              await refreshHistory(id, undefined, true).catch(() => undefined);
            if (mounted.current && epoch.current === localEpoch)
              await refreshIndex().catch(() => undefined);
          }
        } finally {
          // Selection can change while final history/index refresh is pending.
          // Release this send's UI even then, without clearing a newer send.
          if (sendOperation.current === operation) {
            sendOperation.current = undefined;
            if (mounted.current) {
              setSending(false);
              if (epoch.current === localEpoch) {
                const persisted = savedLiveReply(latestHistory.current?.messages ?? [], reply);
                if (persisted || !reply.turnId || !reply.textCursor) setLive(undefined);
                setInputText(undefined);
                setInputAttachments([]);
              }
            }
          }
        }
      }
      return !keepDraft;
    },
    [agentId, agent, restricted, recoveryRequired, cancelHistory, refreshHistory, refreshIndex],
  );

  useEffect(() => {
    const id = conversationId;
    if (
      !active ||
      !id ||
      sending ||
      loadingOlder ||
      history?.conversation.active_turn ||
      !history
    )
      return;
    if (restricted) { continuations.current.delete(id); return; }
    const queued = continuations.current.get(id);
    if (!queued?.length) return;
    continuations.current.delete(id);
    if (history.messages.at(-1)?.error_code === "cancelled") return;
    // Like the web, one turn resumes every card allowed while the last one ran;
    // the first card marks it as a continuation rather than a user message.
    void send(
      queued.map(continuationText).join("\n"),
      undefined,
      undefined,
      queued[0]!.id,
    ).catch((cause) => setError(() => (errorMessage(cause))));
  }, [active, restricted, conversationId, history, sending, loadingOlder, send]);

  async function refreshAfterDecision(id: string, current: () => boolean) {
    try {
      await refreshHistory(id, undefined, true);
      if (current()) await refreshIndex();
    } catch (cause) {
      // The decision has committed. A failed read must not offer a retry of
      // that write or replace the accepted decision with the pending card.
      if (current()) setError(() => (errorMessage(cause)));
    }
  }

  async function decide(acknowledgementId: string, choice: "allow" | "deny") {
    const id = selected.current;
    const generation = epoch.current;
    if (decisionLock.current)
      throw localizedError("Please wait a moment before deciding again.");
    if (
      !id ||
      !mounted.current ||
      !activeRef.current ||
      accountEpoch.current !== getAuthEpoch()
    )
      throw localizedError("Reconnect to decide this request.");
    if (Date.now() - lastDecision.current < 750)
      throw localizedError("Please wait a moment before deciding again.");
    lastDecision.current = Date.now();
    decisionLock.current = true;
    setDeciding(acknowledgementId);
    setError(undefined);
    const current = () =>
      mounted.current &&
      selected.current === id &&
      epoch.current === generation &&
      accountEpoch.current === getAuthEpoch();
    try {
      const row = await assistantApi.decide(id, acknowledgementId, choice);
      if (!current()) return;
      cancelHistory();
      const snapshot = latestHistory.current;
      if (snapshot?.conversation.id === id)
        updateHistory({
          ...snapshot,
          acknowledgements: snapshot.acknowledgements.map((item) =>
            item.id === row.id ? row : item,
          ),
        });
      if (choice === "allow" && needsClientContinuation(row)) {
        continuations.current.set(id, [
          ...(continuations.current.get(id) ?? []),
          row,
        ]);
      }
    } catch (cause) {
      if (current()) setError(() => (errorMessage(cause)));
      // Modal confirmations also need the failure inside their own visible UI.
      throw cause;
    } finally {
      decisionLock.current = false;
      if (current()) setDeciding(undefined);
    }
    if (current()) await refreshAfterDecision(id, current);
  }

  async function decideApproval(approvalId: string, approved: boolean) {
    const id = selected.current;
    const generation = epoch.current;
    const row = latestHistory.current?.approvals.find(
      (item) => item.id === approvalId,
    );
    if (decisionLock.current)
      throw localizedError("Please wait a moment before deciding again.");
    if (row?.decision_destination === "originating_owner_chat")
      throw localizedError("Review this request in your original private chat with NyxBot.");
    if (
      !id ||
      !mounted.current ||
      !activeRef.current ||
      accountEpoch.current !== getAuthEpoch()
    )
      throw localizedError("Reconnect to decide this request.");
    if (row?.execution_proposal)
      throw localizedError("Review this execution permission in the web app.");
    if (
      !row ||
      !Number.isFinite(Date.parse(row.expires_at)) ||
      Date.parse(row.expires_at) <= Date.now() ||
      latestHistory.current?.conversation.agent?.destroyed
    )
      throw localizedError("This request is no longer available. Refresh its latest state.");
    if (Date.now() - lastDecision.current < 750)
      throw localizedError("Please wait a moment before deciding again.");
    lastDecision.current = Date.now();
    decisionLock.current = true;
    setDeciding(approvalId);
    setError(undefined);
    const key = `${approvalId}:${approved}`;
    if (!approvalKeys.current.has(key))
      approvalKeys.current.set(
        key,
        createIdempotencyKey("decision", approvalId),
      );
    const current = () =>
      mounted.current &&
      selected.current === id &&
      epoch.current === generation &&
      accountEpoch.current === getAuthEpoch();
    try {
      await assistantApi.decideApproval(
        approvalId,
        approved,
        approvalKeys.current.get(key)!,
      );
      if (!current()) return;
      cancelHistory();
      const snapshot = latestHistory.current;
      if (snapshot?.conversation.id === id)
        updateHistory({
          ...snapshot,
          approvals: snapshot.approvals.filter((item) => item.id !== approvalId),
        });
    } catch (cause) {
      if (current()) setError(() => (errorMessage(cause)));
      throw cause;
    } finally {
      decisionLock.current = false;
      if (current()) setDeciding(undefined);
    }
    if (current()) await refreshAfterDecision(id, current);
  }

  async function checkRecovery(messageId: string) {
    const id = selected.current;
    const generation = epoch.current;
    if (!id || !activeRef.current)
      throw localizedError("Reconnect to check retry availability.");
    let recovery: NonNullable<AssistantMessage["recovery"]>;
    try {
      recovery = await assistantApi.recovery(id, messageId);
    } catch {
      const previous = latestHistory.current?.messages.find(
        (row) => row.id === messageId,
      )?.recovery;
      recovery = {
        status: "review" as const,
        reason: "status_unavailable",
        text: previous?.text ?? null,
        attachments: previous?.attachments ?? [],
      };
    }
    if (
      !mounted.current ||
      selected.current !== id ||
      epoch.current !== generation
    )
      return undefined;
    if (consumedRetries.current.has(`${id}:${messageId}`))
      recovery = { ...recovery, status: "review", reason: "already_retried" };
    const current = latestHistory.current;
    if (current)
      updateHistory({
        ...current,
        messages: current.messages.map((row) =>
          row.id === messageId ? { ...row, recovery } : row,
        ),
      });
    return recovery;
  }

  async function retry(messageId: string) {
    const id = selected.current;
    const recovery = await checkRecovery(messageId);
    if (!recovery || selected.current !== id) return;
    if (recovery.status !== "available" || recovery.text === null)
      throw new Error(recoveryReason(recovery.reason));
    const message = latestHistory.current?.messages.find(
      (row) => row.id === messageId,
    );
    if (!message || consumedRetries.current.has(`${id}:${messageId}`)) return;
    // Claim before the send; an interrupted admission cannot replay effects.
    consumedRetries.current.add(`${id}:${messageId}`);
    try {
      const accepted = await send(recovery.text, message.turn_id);
      if (!accepted) consumedRetries.current.delete(`${id}:${messageId}`);
    } catch (cause) {
      if (
        cause instanceof ApiError &&
        restoreRefusedAssistantSend(cause, false)
      )
        consumedRetries.current.delete(`${id}:${messageId}`);
      throw cause;
    }
  }

  async function stop() {
    const id = selected.current;
    if (!id || mutating) return;
    continuations.current.delete(id);
    const operation = sendOperation.current;
    setMutating(true);
    try {
      await assistantApi.stop(id);
      if (operation && sendOperation.current === operation) operation.stopAccepted = true;
      if (mounted.current && selected.current === id)
        await refreshHistory(id, undefined, true);
    } catch (cause) {
      if (mounted.current && selected.current === id)
        setError(() => (errorMessage(cause)));
    } finally {
      if (mounted.current) setMutating(false);
    }
  }

  async function loadOlder() {
    const id = selected.current;
    const currentHistory = latestHistory.current;
    const before = currentHistory?.before_seq;
    if (!id || !currentHistory || !before || loadingOlder) return false;
    const firstSeq = currentHistory.messages[0]?.seq ?? before;
    const localEpoch = epoch.current;
    const operation = reopenSequence.current;
    setLoadingOlder(true);
    try {
      const history = await refreshHistory(id, before);
      return (history?.messages[0]?.seq ?? firstSeq) < firstSeq;
    } catch (cause) {
      if (
        mounted.current &&
        selected.current === id &&
        epoch.current === localEpoch &&
        reopenSequence.current === operation
      )
        setError(() => (errorMessage(cause)));
      return false;
    } finally {
      if (
        mounted.current &&
        selected.current === id &&
        epoch.current === localEpoch
      )
        setLoadingOlder(false);
    }
  }

  return {
    active,
    agentId,
    agent,
    restricted,
    agents: agents.data?.agents ?? [],
    agentsLoading: agents.isPending,
    agentsError: agents.isError ? errorMessage(agents.error) : undefined,
    reloadAgents: () => agents.refetch(),
    indexedAgentId,
    conversationId,
    conversations,
    history,
    live,
    inputText,
    inputAttachments,
    sending,
    loading,
    loadingOlder,
    loadingIndex,
    deciding,
    mutating,
    error:
      error ??
      interruptionError ??
      (history?.unsupported_history_items ? translateApp(HISTORY_UNSUPPORTED)
        : undefined),
    online,
    recoveryRequired,
    interrupted:
      unresolvedInterruption &&
      !!history?.conversation.active_turn &&
      history.conversation.active_turn.turn_id === interruption?.turnId,
    openConversation,
    recover,
    send,
    checkRecovery,
    retry,
    decide,
    decideApproval,
    stop,
    loadOlder,
    loadMoreConversations: () =>
      nextCursor
        ? refreshIndex(nextCursor).catch((cause) =>
            setError(() => (errorMessage(cause))),
          )
        : Promise.resolve(),
    hasMoreConversations: !!nextCursor,
  };
}

function errorMessage(cause: unknown): string {
  if (
    cause &&
    typeof cause === "object" &&
    "name" in cause &&
    cause.name === "ZodError"
  )
    return translateApp(HISTORY_UNAVAILABLE);
  if (cause instanceof ApiError && cause.errorKey === "turn_active")
    return translateApp(
      "The assistant is already working on this chat. Refresh its history.",
    );
  if (cause instanceof ApiError && cause.statusCode === 404)
    return translateApp(
      "This chat is unavailable, or Assistant is not enabled for your account.",
    );
  return cause instanceof Error
    ? historyErrorMessage(cause)!
    : translateApp("Could not reach the assistant. Try again.");
}
