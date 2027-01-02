import { findTurnReply, turnReplyKey } from "../../../../shared/assistantReplyIdentity";
import { readTurnSubscription } from "../../../../shared/assistantTurnResume";
import { modelDisplayName } from "./nyxbot-labels";
import type { OpenWorkspace } from "./workspace-chat";
import { translateUi } from "@/i18n/use-ui-translation";
import { parseHistoryResponse } from "@/schemas/assistant-history-compat";
import { useAssistantPinsStore } from "@/stores/assistant-pins-store";
import { settledInterruptedTurn } from "./interrupted-turn";
import { assistantTitleLanguage } from "@/lib/assistant/title-language";
import { detectedBrowserTimezone } from "@/lib/automation-time";
import { formatCapacityWait } from "./capacity-wait";
import { ApiError } from "@/lib/api-client";
import { AssistantHttpError, assistantHttp, assistantJson } from "@/lib/assistant/assistant-http";
import { billingError } from "@/lib/assistant/billing-error";
import {
  applyDirectTurnEvent,
  drainDirectSseBuffer,
  type DirectTurnEvent,
  type DirectTurnState,
} from "@/lib/assistant/direct-transport";
import { getAssistantIdentityUserId, subscribeAssistantIdentity } from "@/lib/assistant/identity";
import { isNyxAgentConversationId } from "@/lib/assistant/conversation-ids";
import { isAdmittedSendError, markAdmitted } from "@/lib/assistant/send-admission";
import { withAssistantTrace } from "@/lib/assistant/request-error";
import { captureNyxbotError, httpErrorCode, responseCorrelation, type ErrorCorrelation } from "./error-telemetry";
import { formatApprovalHeadline } from "@/lib/approval-labels";
import type { ChatImage, ChatSessionState, ChatMessage } from "@/lib/assistant/chat-types";
import type { RuntimeToolCallInfo } from "@/lib/assistant/runtime-event-semantics";
import { deriveTurnStatus } from "@/lib/assistant/turn-status";
import { pendingChatApproval } from "./pending-decisions";
import {
  nyxAgentAcknowledgementSchema,
  nyxAgentSteeringSchema,
  nyxAgentCapabilitiesSchema,
  nyxAgentConversationSchema,
  nyxAgentHistorySchema,
  nyxAgentIndexSchema,
  nyxAgentEventSchema,
  nyxAgentRecoverySchema,
  type NyxAgentConversation,
  type NyxAgentConversationAgent,
  type NyxAgentHistory,
  type NyxAgentTurnActivity,
  type NyxAgentAttachment,
  type NyxAgentAcknowledgement,
  type NyxAgentApproval,
} from "@/schemas/assistant-nyxagent";

const ROOT = "/assistant/nyxagent";
export const CONTEXT_RESET_NOTICE =
  "The last turn failed, so the assistant continues in a fresh context with a recap of its completed actions, failures and attachments. Rerun only what did not complete.";

type NyxAgentMessage = NyxAgentHistory["messages"][number];
type LiveMessage = DirectTurnState["messages"][number];
type ReplyDelta = Extract<DirectTurnEvent, { event: "block.delta" }>;

const MAX_WITHHELD_DELTAS = 512;
const MAX_WITHHELD_BYTES = 256 * 1024;

interface ReplyRecovery {
  firstMissingCursor: number;
  /** Latest missing cursor or withheld delta, excluding handled non-text events. */
  throughCursor: number;
  deltas: ReplyDelta[] | undefined;
  bufferedBytes: number;
}

function deltaBytes(delta: ReplyDelta) {
  return 2 * (delta.block_id.length + delta.text.length);
}

function withholdDelta(recovery: ReplyRecovery, delta: ReplyDelta) {
  recovery.throughCursor = delta.cursor;
  if (!recovery.deltas) return;
  recovery.bufferedBytes += deltaBytes(delta);
  if (recovery.deltas.length >= MAX_WITHHELD_DELTAS || recovery.bufferedBytes > MAX_WITHHELD_BYTES) {
    recovery.deltas = undefined;
  } else {
    recovery.deltas.push(delta);
  }
}

interface LiveTurn {
  /** Bound by this send's turn ID or a checkpoint matching its streamed block. */
  streamTurnId?: string;
  resumeController: AbortController;
  stopRequested?: boolean;
  streamBlockId?: string;
  state: DirectTurnState;
  conversation: NyxAgentConversation;
  controller: AbortController;
  baseMessageIds: ReadonlySet<string>;
  resetBeforeMessageId?: string;
  machineHandoff?: NonNullable<NyxAgentMessage["turn_metadata"]>["machine_handoff"];
  connectLinks?: ChatMessage["connectLinks"];
  retrying?: boolean;
  settled?: NyxAgentMessage;
  replyCursor?: number;
  replyId?: string;
  replyKey: string;
  terminal?: "completed" | "failed" | "cancelled";
  missingReply?: { messageId: string; blockId: string; cursor: number };
  recovery?: ReplyRecovery;
}

type ActiveTurn = NonNullable<NyxAgentConversation["active_turn"]>;

function matchesLiveTurn(turn: LiveTurn, activeTurn: ActiveTurn) {
  if (turn.recovery && turn.streamBlockId !== undefined && activeTurn.reply &&
      activeTurn.reply.block_id !== turn.streamBlockId) return false;
  if (turn.streamTurnId) return activeTurn.turn_id === turn.streamTurnId;
  if (turn.recovery) {
    return turn.streamBlockId !== undefined && activeTurn.reply?.block_id === turn.streamBlockId;
  }
  const currentTurn = turn.state.activeTurn?.turnId ?? turn.conversation.active_turn?.turn_id;
  return !currentTurn || currentTurn === activeTurn.turn_id;
}

function matchesLiveReply(turn: LiveTurn, activeTurn: ActiveTurn) {
  const reply = activeTurn.reply;
  if (!reply || !matchesLiveTurn(turn, activeTurn)) return false;
  const missing = turn.missingReply;
  return missing
    ? reply.message_id === missing.messageId && reply.block_id === missing.blockId
    : !turn.replyId || reply.message_id === turn.replyId;
}

/** Returns true when replay reaches another gap and needs a fresh history read. */
function restoreReply(turn: LiveTurn, activeTurn: ActiveTurn): boolean {
  const reply = activeTurn.reply;
  if (turn.terminal || !reply || !matchesLiveReply(turn, activeTurn) || reply.cursor <= (turn.replyCursor ?? 0)) return false;
  const missing = turn.missingReply;
  if (missing && reply.cursor < missing.cursor) return false;
  const recovery = turn.recovery;
  if (recovery) {
    const requiredCursor = recovery.deltas ? recovery.firstMissingCursor : recovery.throughCursor;
    if (reply.cursor < requiredCursor) return false;
  }
  if (reply.block_id === turn.streamBlockId) turn.streamTurnId ??= activeTurn.turn_id;
  let { cursor, text } = reply;
  if (recovery?.deltas) {
    let consumed = 0;
    for (const delta of recovery.deltas) {
      if (delta.cursor > cursor) {
        if (delta.cursor !== cursor + 1 || delta.block_id !== reply.block_id) break;
        text += delta.text;
        cursor = delta.cursor;
      }
      recovery.bufferedBytes -= deltaBytes(delta);
      consumed++;
    }
    recovery.deltas.splice(0, consumed);
  }
  const message: LiveMessage = {
    id: reply.message_id, role: "assistant", schema_version: 1,
    created_at: activeTurn.started_at,
    blocks: [{ type: "text", block_id: reply.block_id, text }],
  };
  const found = turn.state.messages.some((row) => row.id === reply.message_id);
  turn.state = {
    ...turn.state,
    lastCursor: Math.max(reply.cursor, turn.state.lastCursor),
    activeTurn: turn.state.activeTurn ?? { turnId: activeTurn.turn_id, status: "running", error: null },
    messages: found
      ? turn.state.messages.map((row) => row.id === reply.message_id ? message : row)
      : [...turn.state.messages, message],
  };
  turn.replyCursor = cursor;
  turn.replyId = reply.message_id;
  turn.missingReply = undefined;
  if (recovery && cursor < recovery.throughCursor) {
    recovery.firstMissingCursor = cursor + 1;
    return true;
  }
  turn.recovery = undefined;
  return false;
}

function applyLiveEvent(turn: LiveTurn, event: DirectTurnEvent) {
  if (event.event === "message.started" && event.role === "assistant") {
    turn.replyId = event.message_id;
    turn.missingReply = undefined;
  }
  if ("block_id" in event) turn.streamBlockId = event.block_id;
  if (event.event === "block.started" && turn.recovery &&
    !turn.state.messages.some((row) => row.id === event.message_id)) {
    // A block names its reply even when the preceding message.started was lost.
    turn.missingReply = { messageId: event.message_id, blockId: event.block_id, cursor: event.cursor };
  }
  if (turn.recovery && event.event === "block.delta") {
    withholdDelta(turn.recovery, event);
    turn.state = { ...turn.state, lastCursor: event.cursor };
    return;
  }
  turn.state = applyDirectTurnEvent(turn.state, event);
  if (event.event === "block.started" || event.event === "block.delta" || event.event === "block.completed") {
    // A full block repairs the text only if its message and block actually exist.
    if (turn.recovery && (turn.missingReply ||
      !turn.state.messages.some((row) => row.blocks.some((block) => block.block_id === event.block_id)))) {
      turn.recovery.throughCursor = event.cursor;
      return;
    }
    turn.replyCursor = event.cursor;
    turn.recovery = undefined;
  }
}

type TurnReplyKeys = { pending: string; replies: Map<string, string> };

function liveReplies(turn: LiveTurn) {
  return turn.state.messages.filter((message) =>
    message.role === "assistant" && !turn.baseMessageIds.has(message.id));
}

function replyKeysForRows(
  keys: TurnReplyKeys,
  rows: readonly NyxAgentMessage[],
  allowChangedId: boolean,
): Map<string, string> {
  const matches = new Map<string, string>();
  const ordinary = rows.filter((row) => !row.voice && row.via !== "voice");
  for (const row of ordinary) {
    const key = keys.replies.get(row.id);
    if (key) matches.set(row.id, key);
  }
  if (allowChangedId) {
    const matchedKeys = new Set(matches.values());
    const unmatchedKeys = [...new Set(keys.replies.values())].filter((key) => !matchedKeys.has(key));
    const unmatchedRows = ordinary.filter((row) => !matches.has(row.id));
    const key = keys.replies.size ? unmatchedKeys.length === 1 ? unmatchedKeys[0] : undefined : keys.pending;
    if (key && unmatchedRows.length === 1) matches.set(unmatchedRows[0]!.id, key);
  }
  return matches;
}

function toolCalls(
  activities: readonly NyxAgentTurnActivity[] | undefined,
  conversationId?: string,
): { toolCalls?: RuntimeToolCallInfo[] } {
  if (!activities?.length) return {};
  return {
    toolCalls: activities.map((activity) => ({
      id: activity.id,
      ...(activity.machine ? { machine: activity.machine, conversationId } : {}),
      name: activity.label,
      status:
        activity.status === "running" ? "running" : activity.status === "error" ? "error" : activity.status === "completed" ? "done" : "unknown",
      startedAt: Date.parse(activity.started_at),
      finishedAt: activity.ended_at ? Date.parse(activity.ended_at) : undefined,
      failure: activity.failure,
      ...(activity.memory_recovery ? { memoryRecovery: activity.memory_recovery } : {}),
      ...(activity.service_outcome ? { serviceOutcome: activity.service_outcome } : {}),
      decision: activity.decision,
    })),
  };
}

function supportedFeedback(value: NyxAgentMessage["feedback"]): ChatMessage["feedback"] {
  return value?.vote === "up" || value?.vote === "down" ? { ...value, vote: value.vote } : undefined;
}

function images(
  conversationId: string | undefined,
  attachments: readonly NyxAgentAttachment[] | undefined,
): { images?: ChatImage[] } {
  if (!conversationId || !attachments?.length) return {};
  return {
    images: attachments.map((attachment) => ({
      id: attachment.id,
      ...(attachment.pdf ? { pdf: attachment.pdf } : {}),
      expired: attachment.expired,
      endpoint: `${path(conversationId)}/attachments/${encodeURIComponent(attachment.id)}`,
      contentType: attachment.content_type,
      label: attachment.label,
      ...(attachment.origin === "generated_artifact" ? {
        filename: attachment.filename ?? undefined,
        source: attachment.source ?? undefined,
        resultVersion: attachment.result_version ?? undefined,
        previewKind: attachment.preview_kind ?? undefined,
        size: attachment.size,
        expiresAt: attachment.expires_at ?? undefined,
      } : attachment.origin === "tool" && (attachment.preview_kind === "video" || attachment.source === "cma") ? {
        filename: attachment.filename ?? undefined,
        source: attachment.source ?? undefined,
        previewKind: attachment.preview_kind ?? undefined,
        size: attachment.size,
        expiresAt: attachment.expires_at ?? undefined,
      } : {}),
      origin: attachment.origin || undefined,
      ...(attachment.image_input ? { imageInput: attachment.image_input } : {}),
      ...(attachment.image_input_reason ? { imageInputReason: attachment.image_input_reason } : {}),
    })),
  };
}

function path(id: string): string {
  if (!isNyxAgentConversationId(id)) throw new Error("Conversation not found.");
  return `${ROOT}/conversations/${id}`;
}

export function modelFailureMessage(code: string | null): string | undefined {
  if (code === "model_silent") return translateUi("The AI model stopped answering.");
  if (code === "model_connection_lost") return translateUi("The connection to the AI model was lost.");
}

export function storedError(
  code: string | null,
  capacityWaitMs?: number | null,
  modelRouteReason?: string,
  outcome?: ChatMessage["actionOutcome"] | "pending",
): string {
  const modelFailure = modelFailureMessage(code);
  if (modelFailure) return modelFailure;
  if (outcome === "pending" || (outcome?.complete && !outcome.retry_warning)) {
    if (code === "credential_revoked") return translateUi("NyxID rejected the assistant credential during this turn.");
    if (code === "outcome_unknown") return translateUi("The assistant could not complete this turn.");
    if (code === "model_interrupted") return translateUi("The model's response was interrupted.");
    if (code === "turn_lost") return translateUi("This turn was interrupted.");
    if (code === "internal_error") return translateUi("NyxBot hit an internal error on this turn.");
    if (code === "idle_timeout") return translateUi("The assistant stopped responding.");
  }
  const billing = billingError(code);
  if (billing) return billing.message;
  if (code === "tool_budget_exhausted" || code === "turn_timeout") return "This task reached its automatic continuation limit. Its context is saved; resume to continue, or adjust the limit in NyxBot settings.";
  if (code === "continuation_no_progress") return "Paused because the task repeated without progress. Its context is saved; give it new guidance.";
  if (code === "idle_timeout") return "The assistant stopped responding. Check what it already did before asking it to continue.";
  if (code === "outcome_unknown") {
    return "The previous operation may have taken effect. Check its result before trying again.";
  }
  if (code === "credential_invalid") return "The assistant credential could not be accepted.";
  if (code === "credential_revoked") return translateUi("NyxID rejected the assistant credential during this turn. Review completed actions before retrying.");
  if (code === "model_not_configured") return "This assistant profile is unavailable. Choose another model in the model selector.";
  if (code === "model_unavailable") return "The selected model is unavailable. Choose another model in the model selector.";
  if (code === "model_connection_required") return translateUi("Review the model connection in Connections. Start a new message with /service followed by its connection ID and your request.");
  if (code === "model_policy_denied") return translateUi("An approval policy denies this model call. Review the model service's Deny rules in Approval settings; for organization policy, ask its administrator.");
  if (code === "model_org_approval_required") return translateUi("The organization requires approval for this model service. Ask its administrator to review the policy in Approval settings.");
  if (code === "model_approval_required") return translateUi("This model request requires approval that this thread cannot present. Review Approval settings before retrying.");
  if (code === "model_interrupted") return "The model's response was interrupted. Some actions may already have completed — check them before retrying.";
  if (code === "session_busy") return "The assistant session is busy. Try again shortly.";
  if (code === "queue_timeout") return "Your other NyxBot replies were still running, so this message was not started. Send it again.";
  if (code === "capacity_exceeded") {
    const waited = capacityWaitMs != null && capacityWaitMs > 0
      ? ` (waited ${formatCapacityWait(capacityWaitMs)})` : "";
    return `NyxBot is at capacity right now${waited}. Try again shortly.`;
  }
  if (code === "turn_lost") return "This turn was interrupted; check which actions completed before retrying.";
  if (code === "internal_error") return "NyxBot hit an internal error on this turn. Check which actions completed before retrying.";
  if (code === "assistant_unavailable") return "The assistant could not complete this turn. Try again.";
  if (code === "first_byte_timeout") return "The assistant did not start responding in time. Try again.";
  if (code === "invalid_stream") return "The assistant stream ended unexpectedly. Try again.";
  if (code === "output_too_large") return "The assistant reached its response limit.";
  if (code === "guest_model_route_required") {
    const setup = ["model_route_unavailable", "model_connection_unavailable", "credits_unavailable",
      "setup_timeout", "setup_capacity"].includes(modelRouteReason ?? "");
    return setup
      ? "Visitor setup could not finish. The owner has been notified. Please try again later."
      : "This assistant can't answer right now. Please try again later.";
  }
  if (code === "nyxid_error") return "NyxID could not authorize the assistant operation.";
  if (code === "stale_response") return "The assistant context changed. Start a new turn.";
  if (code === "context_unavailable") return "The assistant context could not be restored. Try a new turn.";
  return "The assistant could not complete this turn.";
}

export function contextResetCopy(reason: string | null | undefined): string {
  switch (reason) {
    case "turn_failed": return CONTEXT_RESET_NOTICE;
    case "instructions_changed": return "Instructions changed; the assistant context was refreshed.";
    case "model_changed": return "The model changed; the assistant context was refreshed.";
    case "session_lost": return "The assistant session expired; a fresh context will be used.";
    case "audience_changed": return "The conversation audience changed; the assistant context was refreshed.";
    case "guest_turn": return "This guest turn uses a separate assistant context.";
    case "guest_media_turn": return "The assistant context was refreshed to keep guest attachments limited to their own turn.";
    case "stopped": return "The turn was stopped, so the assistant continues in a fresh context with a recap. Check what the stopped turn finished before rerunning it.";
    case "credential_replaced": return "The assistant's key was replaced, so it continues in a fresh context with a recap of this chat.";
    case "user_reset": return "You reset the working context.";
    default: return CONTEXT_RESET_NOTICE;
  }
}

class NyxAgentDeadlineError extends Error {
  constructor() {
    super("The connection was interrupted. The assistant may still be working.");
    this.name = "NyxAgentDeadlineError";
  }
}

async function subscriptionDeadline<T>(
  operation: Promise<T>,
  milliseconds: number,
  controller: AbortController,
): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  try {
    return await Promise.race([
      operation,
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => {
          const error = new NyxAgentDeadlineError();
          controller.abort(error);
          reject(error);
        }, milliseconds);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

/** Only a presentation cache. MongoDB owns transcripts, running turns and stop. */
export class NyxAgentTransport {
  private generation = 0;
  private interrupted = new Map<string, { turnId?: string; message: string }>();
  private owner = getAssistantIdentityUserId();
  private revision = 0;
  private mutationRevision = 0;
  private rowRevisions = new Map<string, number>();
  private pendingTitles = new Map<string, string>();
  private listeners = new Set<() => void>();
  private historyReadObservers = new Set<(id: string) => (error: unknown) => void>();
  private index = new Map<string, NyxAgentConversation>();
  private histories = new Map<string, NyxAgentHistory>();
  private historyRequests = new Map<string, number>();
  private historyApplied = new Map<string, number>();
  private consumedRetries = new Map<string, Set<string>>();
  private acceptedTurns = new Map<string, string>();
  private endedTurns = new Map<string, Set<string>>();
  private terminalOutcomes = new Map<string, { turnId: string; status: "completed_text" | "error" | "stopped" }>();
  private reviewCards = new Map<string, string>();
  private live = new Map<string, LiveTurn>();
  private requests = new Set<AbortController>();
  private draftModel = "nyxagent/chat";
  // Views reused while their source is unchanged, so a streamed token or a
  // history refresh re-renders only the rows that actually changed.
  private settledViews = new WeakMap<NyxAgentMessage, ChatMessage>();
  private liveViews = new WeakMap<LiveMessage, { id?: string; settled?: NyxAgentMessage; view: ChatMessage }>();
  private views = new Map<string, Map<string, ChatMessage>>();
  private replyKeys = new Map<string, Map<string, TurnReplyKeys>>();
  /** Per reply: its folded decisions, kept by reference while unchanged. */
  private decisionViews = new Map<string, { key: string; rows: readonly NyxAgentAcknowledgement[] }>();

  private rememberEndedTurn(id: string, turnId: string) {
    const ended = this.endedTurns.get(id) ?? new Set<string>();
    ended.add(turnId);
    this.endedTurns.set(id, ended);
  }

  private withoutEndedTurn(conversation: NyxAgentConversation) {
    const turn = conversation.active_turn;
    return turn && this.endedTurns.get(conversation.id)?.has(turn.turn_id)
      ? { ...conversation, active_turn: null } : conversation;
  }

  private rememberReplyKeys(id: string, turnId: string, live?: LiveTurn, additionalReplyId?: string) {
    const turns = this.replyKeys.get(id) ?? new Map<string, TurnReplyKeys>();
    const keys = turns.get(turnId) ?? { pending: live?.replyKey ?? turnReplyKey(id, turnId), replies: new Map<string, string>() };
    for (const reply of live ? liveReplies(live) : []) {
      if (keys.replies.has(reply.id)) continue;
      keys.replies.set(reply.id, keys.replies.size ? `${keys.pending}:${reply.id}` : keys.pending);
    }
    if (additionalReplyId && !keys.replies.has(additionalReplyId)) {
      keys.replies.set(additionalReplyId, keys.replies.size ? `${keys.pending}:${additionalReplyId}` : keys.pending);
    }
    turns.set(turnId, keys);
    this.replyKeys.set(id, turns);
    return keys;
  }

  constructor() {
    subscribeAssistantIdentity(() => this.clear());
  }

  readonly subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };

  /** Capture source authority before I/O, including pagination and internal refreshes. */
  observeHistoryReads(observer: (id: string) => (error: unknown) => void): () => void {
    this.historyReadObservers.add(observer);
    return () => this.historyReadObservers.delete(observer);
  }

  readonly getRevision = () => this.revision;

  private changed() {
    this.revision += 1;
    for (const listener of this.listeners) listener();
  }

  clear() {
    this.generation += 1;
    this.interrupted.clear();
    this.mutationRevision += 1;
    this.rowRevisions.clear();
    this.pendingTitles.clear();
    this.owner = getAssistantIdentityUserId();
    for (const request of this.requests) request.abort();
    this.requests.clear();
    this.live.clear();
    this.index.clear();
    this.histories.clear();
    this.historyRequests.clear();
    this.historyApplied.clear();
    this.consumedRetries.clear();
    this.acceptedTurns.clear();
    this.endedTurns.clear();
    this.terminalOutcomes.clear();
    this.reviewCards.clear();
    this.views.clear();
    this.replyKeys.clear();
    this.decisionViews.clear();
    this.draftModel = "nyxagent/chat";
    this.changed();
  }

  private identity() {
    if (this.owner !== getAssistantIdentityUserId()) this.clear();
    if (!this.owner) throw new Error("Sign in to use the assistant.");
    return this.generation;
  }

  private current(generation: number) {
    if (generation !== this.generation || this.owner !== getAssistantIdentityUserId()) {
      throw new DOMException("Identity changed", "AbortError");
    }
  }

  /** Known threads, newest first; only `agentId`'s when given. */
  getConversations(agentId?: string) {
    return [...this.index.values()]
      .filter((row) => !row.workspace_review && (agentId === undefined || row.agent?.id === agentId))
      .sort((a, b) => b.last_message_at.localeCompare(a.last_message_at));
  }

  /** The cached row for any thread, whichever agent it belongs to. */
  getConversation(id?: string): NyxAgentConversation | undefined {
    if (!id) return undefined;
    const live = this.live.get(id);
    if (live && !live.terminal && !live.settled) return live.conversation;
    const stored = this.histories.get(id)?.conversation;
    const indexed = this.index.get(id);
    return stored?.active_turn || !indexed?.active_turn ? stored ?? indexed ?? live?.conversation : indexed;
  }

  /** Drop locally held conversations when an agent is removed or access ends. */
  forgetAgent(agentId: string) {
    this.mutationRevision += 1;
    for (const row of this.getConversations(agentId)) {
      this.rowRevisions.set(row.id, (this.rowRevisions.get(row.id) ?? 0) + 1);
      this.live.get(row.id)?.controller.abort();
      this.live.delete(row.id);
      this.decisionViews.delete(row.id);
      this.index.delete(row.id);
      this.histories.delete(row.id);
      this.consumedRetries.delete(row.id);
      this.acceptedTurns.delete(row.id);
      this.endedTurns.delete(row.id);
      this.terminalOutcomes.delete(row.id);
      this.reviewCards.delete(row.id);
      this.views.delete(row.id);
      this.replyKeys.delete(row.id);
      this.interrupted.delete(row.id);
    }
    this.changed();
  }

  getHistory(id?: string) {
    return id ? this.histories.get(id) : undefined;
  }

  /** Transient browser state, reconciled with the exact saved turn, never persisted. */
  getInterruption(id?: string): string | undefined {
    const key = id ?? "draft";
    const notice = this.interrupted.get(key);
    if (!notice) return undefined;
    const settled = settledInterruptedTurn(this.histories.get(key), notice.turnId);
    if (settled?.error_code === "turn_lost") {
      return withAssistantTrace(storedError("turn_lost", undefined, undefined, settled.action_outcome), settled.turn_id);
    }
    return settled ? undefined : notice.message;
  }

  hasUnsettledInterruption(id?: string): boolean {
    const key = id ?? "draft";
    const notice = this.interrupted.get(key);
    return !!notice && !settledInterruptedTurn(this.histories.get(key), notice.turnId);
  }

  getModel(id?: string) {
    return (id ? this.getConversation(id)?.model : this.draftModel) ?? "nyxagent/chat";
  }

  setModel(model: string) {
    this.draftModel = model;
    this.changed();
  }

  isRunning(id?: string) {
    const live = this.live.get(id ?? "draft");
    return Boolean(live && !live.terminal && !live.settled) || !!this.getActiveTurnId(id);
  }

  /** Every thread, or only one agent's threads when `agentId` is given. */
  async list(agentId?: string) {
    const generation = this.identity();
    const mutationRevision = this.mutationRevision;
    let cursor: string | null = null;
    const seen = new Set<string>();
    const rows = new Map<string, NyxAgentConversation>();
    const scope = agentId ? `&agent_id=${encodeURIComponent(agentId)}` : "";
    do {
      const query: string = cursor ? `&cursor=${encodeURIComponent(cursor)}` : "";
      const page: ReturnType<typeof nyxAgentIndexSchema.parse> = parseHistoryResponse(nyxAgentIndexSchema,
        await assistantJson(`${ROOT}/conversations?limit=100${scope}${query}`),
      );
      this.current(generation);
      for (const row of page.conversations) {
        const title = this.pendingTitles.get(row.id);
        rows.set(row.id, title === undefined ? row : { ...row, title, title_source: "user" });
      }
      cursor = page.next_cursor;
      if (cursor && seen.has(cursor)) throw new Error("Invalid assistant pagination.");
      if (cursor) seen.add(cursor);
      if (seen.size > 1000) throw new Error("Assistant history is too large to load.");
    } while (cursor);
    if (mutationRevision !== this.mutationRevision) return this.getConversations(agentId);
    for (const [id, turn] of this.live) {
      if (!turn.terminal && !turn.settled && isNyxAgentConversationId(id) && (!agentId || turn.conversation.agent?.id === agentId)) {
        const current = rows.get(id);
        if (current) {
          turn.conversation = { ...turn.conversation, title: current.title, title_source: current.title_source };
        }
        rows.set(id, turn.conversation);
      }
    }
    for (const [id, row] of rows) {
      const reconciled = this.withoutEndedTurn(row);
      const previous = this.getConversation(id);
      rows.set(id, reconciled !== row && previous?.active_turn
        ? { ...reconciled, active_turn: previous.active_turn } : reconciled);
    }
    if (agentId) {
      // Replace only this agent's threads; other agents' rows stay as they are.
      for (const row of this.getConversations(agentId)) this.index.delete(row.id);
      for (const [id, row] of rows) this.index.set(id, row);
    } else {
      this.index = rows;
    }
    this.changed();
    return this.getConversations(agentId);
  }

  async history(id: string, beforeSeq?: number, reviewCard?: string | null) {
    const generation = this.identity();
    const indexedTurnAtRequest = this.index.get(id)?.active_turn;
    const onError = [...this.historyReadObservers].map((observe) => observe(id));
    const request = (this.historyRequests.get(id) ?? 0) + 1;
    this.historyRequests.set(id, request);
    // Internal refreshes and pagination retain the linked card. The route
    // passes null explicitly when the owner leaves that review link.
    if (reviewCard !== undefined) {
      if (reviewCard === null) this.reviewCards.delete(id);
      else this.reviewCards.set(id, reviewCard);
    }
    const card = this.reviewCards.get(id);
    const rowRevision = this.rowRevisions.get(id);
    const query = beforeSeq ? `&before_seq=${String(beforeSeq)}` : "";
    const endpoint = `${path(id)}?limit=100${query}`;
    const controller = new AbortController();
    this.requests.add(controller);
    const fetchHistory = (url: string) => subscriptionDeadline(
      assistantJson(url, { signal: controller.signal, headers: { "Accept-Language": assistantTitleLanguage() } }), 15_000, controller,
    );
    let response: unknown;
    try {
      try {
        response = await fetchHistory(card ? `${endpoint}&card=${encodeURIComponent(card)}` : endpoint);
      } catch (error) {
        // Older replicas reject the additive query field; ordinary history still works.
        if (!card || !(error instanceof ApiError) || error.status !== 400) throw error;
        response = await fetchHistory(endpoint);
      }
    } catch (error) {
      for (const refuse of onError) refuse(error);
      throw error;
    } finally {
      this.requests.delete(controller);
    }
    const page = parseHistoryResponse(nyxAgentHistorySchema, response);
    // New servers keep `approvals` pending-only for older clients.
    page.approvals = page.approval_history ?? page.approvals;
    this.current(generation);
    if (rowRevision !== this.rowRevisions.get(id) || card !== this.reviewCards.get(id)) {
      throw new DOMException("Conversation changed", "AbortError");
    }
    if (page.conversation.id !== id) throw new Error("Assistant conversation mismatch.");
    const existing = this.histories.get(id);
    if (request < (this.historyApplied.get(id) ?? 0) && existing) {
      if (!beforeSeq) return existing;
      page.conversation = existing.conversation;
      page.cma_operations = existing.cma_operations;
    } else if (!beforeSeq || !existing) {
      this.historyApplied.set(id, request);
    }
    if (beforeSeq && existing) {
      page.workspace_cards = existing.workspace_cards;
      page.conversation = existing.conversation;
      page.cma_operations = existing.cma_operations;
    }
    const optimisticTitle = this.pendingTitles.get(id);
    if (optimisticTitle !== undefined) {
      page.conversation = { ...page.conversation, title: optimisticTitle, title_source: "user" };
    }
    if (page.conversation.active_turn && this.acceptedTurns.get(id) === page.conversation.active_turn.turn_id) {
      page.conversation.active_turn = { ...page.conversation.active_turn, waiting_for_capacity: false, capacity_wait_note_origin: null };
    }
    const live = this.live.get(id);
    const previousTurn = existing?.conversation.active_turn;
    if (!beforeSeq && !page.conversation.active_turn) {
      for (const observed of [previousTurn, indexedTurnAtRequest]) {
        if (observed && (!live || live.terminal || live.streamTurnId !== observed.turn_id)) {
          this.rememberEndedTurn(id, observed.turn_id);
        }
      }
    }
    const received = page.conversation;
    page.conversation = this.withoutEndedTurn(received);
    if (page.conversation !== received && previousTurn && !this.endedTurns.get(id)?.has(previousTurn.turn_id)) {
      page.conversation.active_turn = previousTurn;
    }
    const checkpoint = page.conversation.active_turn;
    const streamStillActive = !!live && !live.terminal && checkpoint?.turn_id === live.streamTurnId && !!live.streamTurnId;
    if (checkpoint && previousTurn?.turn_id === checkpoint.turn_id &&
      (previousTurn.reply?.cursor ?? 0) > (checkpoint.reply?.cursor ?? 0) &&
      (!live || matchesLiveReply(live, previousTurn))) {
      checkpoint.reply = previousTurn.reply;
    }
    if (live) {
      const matchingTurn = checkpoint && matchesLiveTurn(live, checkpoint) ? checkpoint : undefined;
      if (matchingTurn && restoreReply(live, matchingTurn)) {
        void this.history(id).catch(() => undefined);
      }
      const turnId = live.streamTurnId;
      const keys = turnId ? this.rememberReplyKeys(id, turnId, live) : undefined;
      const stored = page.messages.filter((message) =>
        message.role === "assistant" && message.turn_id === turnId && !live.baseMessageIds.has(message.id));
      const missingReplyId = live.missingReply?.messageId;
      // Only a current idle page with the exact ordinary reply can settle a gap
      // before a checkpoint has restored the missing start event.
      const savedMissingReply = missingReplyId && !beforeSeq && !received.active_turn
        ? stored.find((message) => message.id === missingReplyId && !message.voice && message.via !== "voice")
        : undefined;
      const matches = keys ? replyKeysForRows(keys, stored, !matchingTurn) : new Map<string, string>();
      const activeKey = live.replyId && keys?.replies.get(live.replyId);
      const active = stored.find((message) => matches.get(message.id) === activeKey && !!activeKey);
      const matchedKeys = new Set(matches.values());
      const allRepliesSaved = !!keys && [...keys.replies.values()].every((key) => matchedKeys.has(key));
      const interrupted = settledInterruptedTurn(page, turnId);
      // A saved earlier reply cannot end the reader for a later reply in the turn.
      const candidate = missingReplyId ? savedMissingReply
        : streamStillActive ? undefined
        : allRepliesSaved && active ? active
        : keys && keys.replies.size > 1 ? undefined
        : findTurnReply(stored, turnId, live.replyId) ?? interrupted;
      const settled = candidate && !live.baseMessageIds.has(candidate.id) ? candidate : undefined;
      if (settled) {
        if (keys && settled.turn_id === turnId) {
          if (savedMissingReply) this.rememberReplyKeys(id, turnId, live, savedMissingReply.id);
          else keys.replies.set(settled.id, activeKey || keys.pending);
        }
        live.settled = settled;
        if (turnId && settled.turn_id === turnId) this.rememberEndedTurn(id, turnId);
        live.controller.abort();
      }
      live.conversation = {
        ...live.conversation,
        title: page.conversation.title,
        title_source: page.conversation.title_source,
        ...(matchingTurn ? { active_turn: matchingTurn } : {}),
      };
    }
    // Preserve older pages during the running-turn poll and deduplicate by seq.
    // An unchanged message keeps its object so its rendered row is reused.
    const merged = new Map((existing?.messages ?? []).map((message) => [message.seq, message]));
    for (const message of page.messages) {
      const previous = merged.get(message.seq);
      const received = this.consumedRetries.get(id)?.has(message.id) && message.recovery
        ? { ...message, recovery: { ...message.recovery, status: "review" as const, reason: "already_retried" } }
        : message;
      merged.set(
        message.seq,
        previous && JSON.stringify(previous) === JSON.stringify(received) ? previous : received,
      );
    }
    const before_seq = beforeSeq || !existing ? page.before_seq : existing.before_seq;
    const history = {
      ...page,
      before_seq,
      messages: [...merged.values()].sort((a, b) => a.seq - b.seq),
    };
    const outcome = this.terminalOutcomes.get(id);
    if (outcome) {
      const latestReply = history.messages.at(-1);
      if ((checkpoint && checkpoint.turn_id !== outcome.turnId) ||
        (latestReply && latestReply.turn_id !== outcome.turnId && history.messages.some((row) => row.turn_id === outcome.turnId && row.seq < latestReply.seq))) {
        this.terminalOutcomes.delete(id);
      }
    }
    this.histories.set(id, history);
    const notice = this.interrupted.get(id);
    const settled = settledInterruptedTurn(history, notice?.turnId);
    if (settled && settled.error_code !== "turn_lost") this.interrupted.delete(id);
    const indexed = this.index.get(id);
    const observedActive = indexed && this.withoutEndedTurn(indexed).active_turn;
    this.index.set(id, !page.conversation.active_turn && observedActive
      ? { ...page.conversation, active_turn: observedActive } : page.conversation);
    this.changed();
    return history;
  }

  private setTitle(id: string, title: string, source: NyxAgentConversation["title_source"]) {
    const row = this.index.get(id);
    if (row) this.index.set(id, { ...row, title, title_source: source });
    const history = this.histories.get(id);
    if (history) this.histories.set(id, { ...history, conversation: { ...history.conversation, title, title_source: source } });
    const live = this.live.get(id);
    if (live) live.conversation = { ...live.conversation, title, title_source: source };
    this.changed();
  }

  async capabilities(id: string) {
    const generation = this.identity();
    const result = nyxAgentCapabilitiesSchema.parse(await assistantJson(`${path(id)}/capabilities`));
    this.current(generation);
    return result;
  }

  async steer(id: string, text: string, turnId: string, clientRequestId: string) {
    const generation = this.identity();
    try {
      const result = nyxAgentSteeringSchema.parse(await assistantJson(`${path(id)}/steer`, {
        method: "POST", body: { text, turn_id: turnId, clientRequestId },
      }));
      this.current(generation);
      return result;
    } finally {
      // Receipt and response metadata arrive through the same history path as
      // another tab's guidance. A refresh failure cannot change acceptance.
      if (generation === this.generation) await this.history(id).catch(() => undefined);
    }
  }

  async rename(id: string, title: string) {
    const generation = this.identity();
    const before = this.getConversation(id);
    if (this.pendingTitles.has(id)) throw new Error("A rename is already in progress.");
    this.pendingTitles.set(id, title.trim());
    this.mutationRevision += 1;
    this.rowRevisions.set(id, (this.rowRevisions.get(id) ?? 0) + 1);
    this.setTitle(id, title.trim(), "user");
    try {
      const row = nyxAgentConversationSchema.parse(
        await assistantJson(path(id), { method: "PATCH", body: { title } }),
      );
      this.current(generation);
      if (row.id !== id) throw new Error("Assistant conversation mismatch.");
      this.setTitle(id, row.title, row.title_source ?? "user");
    } catch (error) {
      if (generation === this.generation && before) this.setTitle(id, before.title, before.title_source);
      throw error;
    } finally {
      if (generation === this.generation) {
        this.pendingTitles.delete(id);
        this.mutationRevision += 1;
        this.rowRevisions.set(id, (this.rowRevisions.get(id) ?? 0) + 1);
      }
    }
  }

  async delete(id: string) {
    const generation = this.identity();
    await assistantJson(path(id), { method: "DELETE" });
    this.current(generation);
    if (this.owner) useAssistantPinsStore.getState().remove(this.owner, id);
    this.mutationRevision += 1;
    this.rowRevisions.set(id, (this.rowRevisions.get(id) ?? 0) + 1);
    this.index.delete(id);
    this.histories.delete(id);
    this.consumedRetries.delete(id);
    this.acceptedTurns.delete(id);
    this.endedTurns.delete(id);
    this.terminalOutcomes.delete(id);
    this.reviewCards.delete(id);
    this.views.delete(id);
    this.replyKeys.delete(id);
    this.interrupted.delete(id);
    this.changed();
  }

  async decide(id: string, acknowledgementId: string, decision: "allow" | "deny", acceptReducedScope = false, consentReview?: string) {
    const generation = this.identity();
    const endpoint = `${path(id)}/acknowledgements/${encodeURIComponent(acknowledgementId)}`;
    const approval = decision === "allow" && consentReview;
    const acknowledgement = nyxAgentAcknowledgementSchema.parse(
      await assistantJson(approval ? endpoint + "/cma-consent" : endpoint, {
        method: "POST",
        appApproval: Boolean(approval),
        body: approval ? { review: consentReview } : { decision, ...(acceptReducedScope ? { accept_reduced_scope: true } : {}) },
      }),
    );
    this.current(generation);
    if (acknowledgement.id !== acknowledgementId) {
      throw new Error("Assistant acknowledgement mismatch.");
    }
    // Fence a history poll that began before this decision committed.
    this.rowRevisions.set(id, (this.rowRevisions.get(id) ?? 0) + 1);
    this.mutationRevision += 1;
    const history = this.histories.get(id);
    if (history) {
      const acknowledgements = history.acknowledgements.map((row) =>
        row.id === acknowledgementId ? acknowledgement : row,
      );
      const conversation = {
        ...history.conversation,
        pending_acknowledgements: acknowledgements.filter((row) => row.status === "pending").length,
      };
      this.histories.set(id, { ...history, conversation, acknowledgements });
      this.index.set(id, conversation);
      this.changed();
    }
    return acknowledgement;
  }

  /**
   * Commit a locally decided proxy approval into cached thread history and
   * fence slower pre-decision history polls from reverting it to pending.
   */
  recordApprovalDecision(
    id: string,
    requestId: string,
    status: NonNullable<NyxAgentApproval["status"]>,
  ) {
    const request = (this.historyRequests.get(id) ?? 0) + 1;
    this.historyRequests.set(id, request);
    this.historyApplied.set(id, request);
    const existing = this.histories.get(id);
    if (!existing) return;
    let updated = false;
    const approvals = existing.approvals.map((row) => {
      if (row.id !== requestId || row.status === status) return row;
      updated = true;
      return { ...row, status };
    });
    if (!updated) return;
    this.histories.set(id, { ...existing, approvals });
    this.changed();
  }

  async stop(id: string) {
    this.identity();
    const live = this.live.get(id);
    await assistantJson(`${path(id)}/stop`, { method: "POST" });
    if (live) {
      live.stopRequested = true;
      live.resumeController.abort();
    }
    // The server settles/persists before we remove the live state. No resend.
  }

  cancelResume(id: string) {
    this.live.get(id)?.resumeController.abort();
  }

  allowResume(id: string) {
    const live = this.live.get(id);
    if (live?.resumeController.signal.aborted && !live.stopRequested) {
      live.resumeController = new AbortController();
    }
  }

  /**
   * Prefer the local stream and the latest transcript. The index can announce
   * a new turn before the next transcript read, and ended IDs are fenced in both.
   */
  getActiveTurnId(id?: string): string | undefined {
    const key = id ?? "draft";
    const stream = this.live.get(key);
    const live = stream && !stream.terminal && !stream.settled ? stream.conversation.active_turn?.turn_id : undefined;
    if (live) return live;
    const historical = this.histories.get(key)?.conversation.active_turn?.turn_id;
    if (historical) return historical;
    return this.index.get(key)?.active_turn?.turn_id ?? undefined;
  }

  continuations(id?: string): number {
    return this.live.get(id ?? "draft")?.state.activeTurn?.continuations ?? this.getHistory(id)?.conversation.active_turn?.continuations ?? 0;
  }

  session(id?: string): ChatSessionState {
    const history = this.getHistory(id);
    const observedLive = this.live.get(id ?? "draft");
    const live = observedLive?.settled ? undefined : observedLive;
    const conversation = id ? this.getConversation(id) : live?.conversation;
    let messages: ChatMessage[] = (history?.messages ?? []).map((message) => {
      const cached = this.settledViews.get(message);
      if (cached) return cached;
      const failed = message.status === "failed" && message.error_code !== "cancelled";
      const view: ChatMessage = {
        actionOutcome: message.action_outcome,
        recovery: message.recovery,
        artifactDelivery: message.artifact_delivery && id ? {state: message.artifact_delivery.state,count: message.artifact_delivery.count,rejected: message.artifact_delivery.rejected,recoveryAvailable: message.artifact_delivery.recovery_available,messageSeq: message.seq,conversationId: id,endpoint: `${path(id)}/messages/${encodeURIComponent(message.id)}/artifact-delivery`} : undefined,
        id: message.id,
        feedback: supportedFeedback(message.feedback),
        role: message.role,
        content: message.text,
        timestamp: Date.parse(message.created_at),
        turnId: message.turn_id,
        status: failed ? "error" : message.error_code === "cancelled" ? "stopped" : message.status === "completed" ? "complete" : "unknown",
        get error() {
          return failed ? storedError(message.error_code, message.error_detail?.capacity_wait_ms,
            message.turn_metadata?.failure_reason?.model_route?.reason, message.action_outcome) : undefined;
        },
        workspaceAsk: message.turn_metadata?.workspace_ask,
        channelBotNotices: message.turn_metadata?.channel_bot_notices,
        connectLinks: message.turn_metadata?.connect_links,
        channelDelivery: message.turn_metadata?.channel_delivery,
        turnMetadata: message.turn_metadata ? { attempts: message.turn_metadata.attempts, capacityWaitMs: message.turn_metadata.capacity_wait_ms } : undefined,
        errorDetail: message.error_detail ? { failureReason: message.turn_metadata?.failure_reason, attempts: message.error_detail.attempts, capacityWaitMs: message.error_detail.capacity_wait_ms, upstreamCode: message.upstream_error_code, stage: message.error_detail.stage, httpStatus: message.error_detail.http_status, upstreamRequestId: message.error_detail.upstream_request_id, responseId: message.error_detail.response_id, continuations: message.error_detail.continuations, turnId: message.error_detail.turn_id, occurredAt: message.error_detail.occurred_at } : undefined,
        errorCode: message.error_code,
        ...toolCalls(message.activities, id),
        ...images(id, message.attachments),
        voice: message.voice,
        via: message.via ?? (message.platform_origin ? "telegram" : null),
        activityTotal: message.activity_total,
        continuedAfterRestart: message.continued_after_restart,
        steering: message.steering,
        continuation_of: message.continuation_of,
        origin: message.origin,
        automation: message.automation
          ? { triggerId: message.automation.trigger_id, runId: message.automation.run_id, label: message.automation.label }
          : undefined,
      };
      this.settledViews.set(message, view);
      return view;
    });
    // The live turn's tool activity arrives through the polled history metadata,
    // which the server records at the MCP boundary; the upstream stream is text only.
    const liveTurnId = live?.streamTurnId ?? live?.state.activeTurn?.turnId ?? conversation?.active_turn?.turn_id;
    const polledTurn = history?.conversation.active_turn;
    const liveActivity =
      polledTurn && (!liveTurnId || polledTurn.turn_id === liveTurnId)
        ? { ...toolCalls(polledTurn.activities, id), ...images(id, polledTurn.attachments), activityTotal: polledTurn.activity_total, continuedAfterRestart: polledTurn.continued_after_restart }
        : {};
    const settledImages = new Map(
      (history?.messages ?? []).map((message) => [message.id, images(id, message.attachments)]),
    );
    const turnStatus = conversation
      ? deriveTurnStatus({
          activeTurn: conversation.active_turn,
          live: Boolean(live && !live.terminal),
          pendingApproval: Boolean(
            (history?.acknowledgements ?? []).some((row) => row.status === "pending")
            || (history?.approvals ?? []).some((row) => pendingChatApproval(row, Date.now())),
          ),
          retrying: Boolean(live?.retrying),
          interrupted: this.hasUnsettledInterruption(id) &&
            this.interrupted.get(id ?? "draft")?.turnId === liveTurnId,
        })
      : null;
    const activeReplyId = live ? live.replyId : conversation?.active_turn?.reply?.message_id;
    const currentKeys = liveTurnId ? this.rememberReplyKeys(id ?? "draft", liveTurnId, live, live ? undefined : activeReplyId) : undefined;
    const keys = this.replyKeys.get(id ?? "draft");
    const activeRenderKey = (activeReplyId ? currentKeys?.replies.get(activeReplyId) : undefined)
      ?? currentKeys?.pending ?? live?.replyKey;
    const savedRenderKeys = new Map<string, string>();
    if (keys?.size && history) {
      const candidates = new Map<string, NyxAgentMessage[]>();
      for (const message of history.messages) {
        if (message.role !== "assistant" || !keys.has(message.turn_id)) continue;
        const rows = candidates.get(message.turn_id);
        if (rows) rows.push(message);
        else candidates.set(message.turn_id, [message]);
      }
      for (const [turnId, rows] of candidates) {
        const identity = keys.get(turnId)!;
        const matches = replyKeysForRows(identity, rows,
          turnId !== polledTurn?.turn_id && (!live || turnId !== liveTurnId));
        for (const [messageId, renderKey] of matches) savedRenderKeys.set(messageId, renderKey);
      }
      messages = messages.map((message) => {
        const renderKey = savedRenderKeys.get(message.id);
        return renderKey ? { ...message, renderKey } : message;
      });
    }
    if (live) {
      const settledMessages = new Map(
        (history?.messages ?? []).map((message) => [message.id, message]),
      );
      const optimistic = live.state.messages.filter((message) => !live.baseMessageIds.has(message.id))
        .filter((message) => message.role === "user" || !savedRenderKeys.has(message.id));
      const localUser = optimistic.find((message) => message.role === "user");
      const matchingUser = (history?.messages ?? []).find((message) =>
        message.role === "user" && !message.steering && !live.baseMessageIds.has(message.id) &&
        (liveTurnId ? message.turn_id === liveTurnId :
          localUser?.attachments?.length && message.text === localUser.blocks[0]?.text &&
          localUser.attachments.every(({ id }) => message.attachments.some((attachment) => attachment.id === id))));

      const additions = optimistic.filter((message) => message.role === "assistant" || !matchingUser)
        .map((message) => {
          const activeReply = message.role === "assistant" && message.id === activeReplyId;
          const streaming = activeReply && !live.terminal;
          const failure = activeReply ? live.state.activeTurn?.error : undefined;
          const settled = settledMessages.get(message.id);
          const settledView = settled && this.settledViews.get(settled);
          if (!streaming && settledView) return settledView;
          const cached = activeReply ? undefined : this.liveViews.get(message);
          if (cached && cached.id === id && cached.settled === settled) return cached.view;
          const view: ChatMessage = {
            actionOutcome: settled?.action_outcome,
            recovery: settled?.recovery,
            artifactDelivery: settled?.artifact_delivery && id ? {state: settled.artifact_delivery.state,count: settled.artifact_delivery.count,rejected: settled.artifact_delivery.rejected,recoveryAvailable: settled.artifact_delivery.recovery_available,messageSeq: settled.seq,conversationId: id,endpoint: `${path(id)}/messages/${encodeURIComponent(settled.id)}/artifact-delivery`} : undefined,
            id: message.id,
            renderKey: message.role === "assistant" ? currentKeys?.replies.get(message.id) : undefined,
            role: settled?.role ?? message.role,
            feedback: supportedFeedback(settled?.feedback),
            errorCode: settled?.error_code ?? failure?.code,
            get error() {
              return failure ? storedError(failure.code, failure.capacity_wait_ms, undefined,
                settled ? settled.action_outcome : "pending") : undefined;
            },
            channelDelivery: settled?.turn_metadata?.channel_delivery,
            connectLinks: settled?.turn_metadata?.connect_links ?? (activeReply ? live.connectLinks : undefined),
            turnMetadata: activeReply ? live.state.activeTurn?.turnMetadata : settled?.turn_metadata
              ? { attempts: settled.turn_metadata.attempts, capacityWaitMs: settled.turn_metadata.capacity_wait_ms } : undefined,
            errorDetail: activeReply && live.state.activeTurn?.error?.stage ? {
              failureReason: live.state.activeTurn.turnMetadata?.failureReason,
              attempts: live.state.activeTurn.error.attempts, capacityWaitMs: live.state.activeTurn.error.capacity_wait_ms,
              stage: live.state.activeTurn.error.stage,
              upstreamCode: live.state.activeTurn.error.upstream_error_code,
              httpStatus: live.state.activeTurn.error.http_status,
              upstreamRequestId: live.state.activeTurn.error.upstream_request_id,
              responseId: live.state.activeTurn.error.response_id,
              continuations: live.state.activeTurn.continuations ?? 0,
              turnId: live.state.activeTurn.turnId ?? "",
            } : undefined,
            steering: settled?.steering,
            continuation_of: settled?.continuation_of ?? message.continuation_of,
            voice: settled?.voice,
            via: settled?.via ?? (settled?.platform_origin ? "telegram" : null),
            turnId: settled?.turn_id ?? (message.role === "assistant" ? liveTurnId : undefined),
            content: message.blocks.map((block) => block.text).join("\n\n"),
            timestamp: Date.parse(message.created_at),
            status: activeReply && live.state.activeTurn?.status === "failed" ? "error" : streaming ? "streaming" : "complete",
            ...(streaming ? { turnStatus } : {}),
            ...(message.attachments?.length
              ? images(id, message.attachments)
              : streaming
                ? liveActivity
                : settledImages.get(message.id)),
          };
          if (!activeReply) this.liveViews.set(message, { id, settled, view });
          return view;
        });
      messages.push(...additions);
    }
    const running = Boolean((live && !live.terminal) || conversation?.active_turn);
    const liveSettled = live?.state.activeTurn && ["completed", "failed", "cancelled"].includes(live.state.activeTurn.status);
    if (running && !liveSettled && !messages.some((message) => message.role === "assistant" && message.renderKey === activeRenderKey && activeRenderKey !== undefined)) {
      messages.push({
        id: activeReplyId ?? `${liveTurnId ?? "pending"}-assistant`,
        renderKey: activeRenderKey,
        turnId: liveTurnId,
        role: "assistant",
        content: live?.recovery ? "" : conversation?.active_turn?.reply?.text ?? "",
        timestamp: conversation?.active_turn ? Date.parse(conversation.active_turn.started_at) : Date.now(),
        status: "streaming",
        ...liveActivity,
        turnStatus,
      });
    }
    if ((conversation?.active_turn?.waiting_for_capacity || conversation?.active_turn?.capacity_wait_note_origin === "nyxid_system") && this.acceptedTurns.get(conversation.id) !== conversation.active_turn?.turn_id) {
      messages = messages.map((message) => message.status === "streaming" ? { ...message, waitingForCapacity: conversation.active_turn?.waiting_for_capacity, queued: conversation.active_turn?.queued, systemNote: conversation.active_turn?.capacity_wait_note_origin === "nyxid_system" ? "capacity_wait" : undefined, capacityWaitStartedAt: conversation.active_turn?.engine_request_started_at ?? conversation.active_turn?.capacity_wait_started_at, capacityWaitDeadline: conversation.active_turn?.capacity_wait_deadline } : message);
    }
    const handoffs = new Map((history?.messages ?? []).flatMap(message => {
      const handoff = message.turn_metadata?.machine_handoff;
      return handoff && message.status === "completed" ? [[message.turn_id, handoff] as const] : [];
    }));
    if (liveTurnId && live?.machineHandoff) handoffs.set(liveTurnId, live.machineHandoff);
    if (handoffs.size) {
      messages = messages.flatMap((message): ChatMessage[] => {
        const handoff = message.turnId && handoffs.get(message.turnId);
        if (message.role !== "assistant" || !handoff) return [message];
        return [message, {
          id: `machine-handoff:${message.turnId}`, role: "system", timestamp: message.timestamp, status: "complete",
          content: handoff.requested
            ? translateUi("Waiting for you on {{machine}}", { machine: handoff.machine })
            : translateUi("Paused while you control {{machine}}", { machine: handoff.machine }),
        }];
      });
    }
    const resetAt = conversation?.context_reset_at;
    if (resetAt || live?.resetBeforeMessageId) {
      const timestamp = resetAt ? Date.parse(resetAt) : Date.now();
      const position = live?.resetBeforeMessageId
        ? messages.findIndex((message) => message.id === live.resetBeforeMessageId)
        : messages.findIndex((message) => message.timestamp > timestamp);
      const replyIndex = messages.findIndex((message) => message.renderKey === activeRenderKey && activeRenderKey !== undefined);
      const fallback = live?.resetBeforeMessageId && replyIndex >= 0 ? replyIndex : messages.length;
      messages.splice(position < 0 ? fallback : position, 0, {
        id: `nyxagent-context-reset:${id ?? "draft"}`,
        role: "system",
        content: contextResetCopy(conversation?.context_reset_reason),
        timestamp,
        status: "complete",
      });
    }
    const notices = (history?.messages ?? []).flatMap((message) => {
      const model = message.turn_metadata?.model_policy_notice;
      return model === undefined ? [] : [{ turn: message.turn_id, at: Date.parse(message.created_at), model }];
    });
    const active = conversation?.active_turn;
    if (active && conversation.policy_notice_at &&
      !notices.some((note) => note.turn === active.turn_id) &&
      Date.parse(conversation.policy_notice_at) >= Date.parse(active.started_at)) {
      notices.push({ turn: active.turn_id, at: Date.parse(conversation.policy_notice_at), model: conversation.model });
    }
    for (const note of notices) {
      const position = messages.findIndex((message) => message.timestamp >= note.at);
      messages.splice(position < 0 ? messages.length : position, 0, {
        id: `model-policy:${note.turn}`, role: "system", timestamp: note.at, status: "complete",
        content: note.model
          ? translateUi("{{model}} is unavailable. Auto chose the model for this turn.", {
            model: modelDisplayName({ id: note.model, label: note.model }),
          })
          : translateUi("Your selected model is unavailable. Auto chose the model for this turn."),
      });
    }
    // Build a linear, exact-turn join. A settled decision folds into its
    // reply's turn summary (beside the tool call that raised it); pending
    // cards, expired requests and authored-skill reviews keep their own virtual row and stable
    // card ID, so deep links and offscreen focusing keep working.
    const replies = new Map(messages.filter((m) => m.role === "assistant" && m.turnId)
      .map((m) => [m.turnId!, m.id]));
    const footers = new Map<string, ChatMessage[]>();
    const folded = new Map<string, NyxAgentAcknowledgement[]>();
    for (const acknowledgement of history?.acknowledgements ?? []) {
      const timestamp = Date.parse(acknowledgement.created_at);
      const receipt: ChatMessage = {
        id: `nyxagent-acknowledgement:${acknowledgement.id}`,
        role: "system", content: acknowledgement.summary, timestamp, status: "complete",
      };
      const reply = acknowledgement.creation_turn_id && replies.get(acknowledgement.creation_turn_id);
      if (acknowledgement.status !== "pending" && acknowledgement.status !== "expired" && reply && !acknowledgement.authored_skill) {
        folded.set(reply, [...(folded.get(reply) ?? []), acknowledgement]);
      } else if (acknowledgement.status !== "pending" && reply) {
        const rows = footers.get(reply) ?? [];
        rows.push(receipt);
        footers.set(reply, rows);
      } else {
        // Legacy/unloaded anchors stay standalone; never infer a turn by time.
        const position = acknowledgement.status === "pending" ? -1
          : messages.findIndex((message) => message.timestamp > timestamp);
        messages.splice(position < 0 ? messages.length : position, 0, receipt);
      }
    }
    if (footers.size) messages = messages.flatMap((message) => [message, ...(footers.get(message.id) ?? [])]);
    if (folded.size) {
      messages = messages.map((message) => {
        const rows = folded.get(message.id);
        if (!rows) return message;
        const key = rows.map((row) => `${row.id}:${row.status}`).join(",");
        const previous = this.decisionViews.get(message.id);
        const decisions = previous?.key === key ? previous.rows : rows;
        this.decisionViews.set(message.id, { key, rows: decisions });
        return { ...message, decisions };
      });
    }
    // Only pending proxy approvals belong at the tail while a tool waits.
    // Settled requests keep their creation position when newer turns arrive.
    const pendingApprovals: ChatMessage[] = [];
    for (const approval of history?.approvals ?? []) {
      const receipt: ChatMessage = {
        id: `nyxagent-approval:${approval.id}`,
        role: "system",
        content: formatApprovalHeadline({
          serviceName: approval.service_name,
          presentation: approval.presentation,
          fallback: approval.summary,
        }),
        timestamp: Date.parse(approval.created_at),
        status: "complete",
      };
      if (pendingChatApproval(approval, Date.now())) {
        pendingApprovals.push(receipt);
      } else {
        const position = messages.findIndex((message) => message.timestamp > receipt.timestamp);
        messages.splice(position < 0 ? messages.length : position, 0, receipt);
      }
    }
    messages.push(...pendingApprovals);
    // Rows rebuilt above with identical fields keep their previous object.
    const previousViews = this.views.get(id ?? "draft");
    const views = new Map<string, ChatMessage>();
    messages = messages.map((message) => {
      const previous = previousViews?.get(message.id);
      const view = previous && sameFields(previous, message) ? previous : message;
      views.set(message.id, view);
      return view;
    });
    this.views.set(id ?? "draft", views);
    const tail = history?.messages.at(-1);
    return {
      clientId: id ?? "nyxagent-draft",
      conversationId: id,
      title: conversation?.title ?? "New chat",
      messages,
      cmaOperations: history?.cma_operations,
      expectedTurnCount: messages.filter((message) => message.role === "user" && !message.steering).length,
      status: running
        ? "streaming"
        : this.terminalOutcomes.get(id ?? "draft")?.status ?? (tail?.error_code === "cancelled"
          ? "stopped"
          : tail?.status === "failed"
            ? "error"
            : "completed_text"),
    };
  }

  async send(
    id: string | undefined,
    text: string,
    onAdopt: (id: string) => void,
    onTurnFailed?: (conversationId: string, turnId: string, code: string) => void,
    /** New threads only: the agent to talk to (the server defaults to NyxBot). */
    options: {
      readonly agent?: NyxAgentConversationAgent;
      readonly model?: string;
      readonly attachmentIds?: string[];
      readonly attachments?: readonly NyxAgentAttachment[];
      readonly adoptExisting?: boolean;
      readonly retryOf?: string;
      readonly openWorkspace?: OpenWorkspace;
      readonly acknowledgementId?: string;
      /** Isolate a handoff's optimistic state from the composer's draft. */
      readonly clientDraftKey?: `handoff:${string}`;
    } = {},
  ) {
    const generation = this.identity();
    if (!id && options.clientDraftKey ? this.live.has(options.clientDraftKey) : this.isRunning(id)) throw new Error("A turn is already active.");
    if ((!text.trim() && !options.attachmentIds?.length && !options.attachments?.length && !options.retryOf) || [...text].length > 32768) {
      throw new Error("Message must contain 1 to 32768 characters.");
    }
    const controller = new AbortController();
    this.requests.add(controller);
    let key = id ?? options.clientDraftKey ?? "draft";
    const now = new Date().toISOString();
    const model = (!id ? options.model : undefined) ?? this.getModel(id);
    const userMessageId = crypto.randomUUID();
    const baseMessages = this.histories.get(key)?.messages ?? [];
    const turn: LiveTurn = {
      resumeController: new AbortController(),
      baseMessageIds: new Set(baseMessages.map((message) => message.id)),
      replyKey: `assistant-reply:${userMessageId}`,
      controller,
      conversation: this.index.get(key) ??
        this.histories.get(key)?.conversation ?? {
          id: key,
          title: provisionalTitle(text),
          title_source: "provisional",
          model,
          created_at: now,
          last_message_at: now,
          message_count: 1,
          pending_acknowledgements: 0,
          active_turn: null,
          context_reset_at: null,
          role: options.agent?.kind === "specialist" ? "subagent" : "orchestrator",
          agent: options.agent ?? null,
          pending_events: 0,
          channel: null,
        },
      state: {
        lastCursor: 0,
        activeTurn: null,
        messages: [
          ...baseMessages.map((message) => ({
            id: message.id,
            // The live stream only distinguishes the reply; session() restores
            // orchestrator and event roles from the settled history.
            role: message.role === "assistant" ? ("assistant" as const) : ("user" as const),
            schema_version: 1 as const,
            created_at: message.created_at,
            continuation_of: message.continuation_of,
            blocks: [{ type: "text" as const, block_id: message.id, text: message.text }],
          })),
          {
            id: userMessageId,
            continuation_of: options.acknowledgementId,
            role: "user",
            schema_version: 1,
            created_at: now,
            blocks: [{ type: "text", block_id: userMessageId, text }],
            attachments: options.attachments,
          },
        ],
      },
    };
    this.interrupted.delete(key);
    this.live.set(key, turn);
    this.changed();
    let adopted = Boolean(id) && !options.adoptExisting;
    let terminal = false;
    let responded = false;
    let traceId: string | null = null;
    let interruption: Error | undefined;
    let streamError: unknown;
    const startedAt = Date.now();
    let errorReported = false;
    let correlation: ErrorCorrelation = {};
    const reportFailure = (error: unknown, upstreamCode?: string, turnId?: string) => {
      if (errorReported || generation !== this.generation) return;
      // Deadline aborts are failures; identity changes and user stops are not.
      const recoveredFailure = turn.settled?.status === "failed" && turn.settled.error_code !== "cancelled";
      const timedOut = error instanceof NyxAgentDeadlineError || controller.signal.reason instanceof NyxAgentDeadlineError;
      if (controller.signal.aborted && !timedOut && !recoveredFailure) return;
      errorReported = true;
      const http = error instanceof ApiError ? error : undefined;
      captureNyxbotError({
        code: upstreamCode ? "NYXBOT_RUN_ERROR" : http ? httpErrorCode(http.status)
          : timedOut ? (responded ? "NYXBOT_STREAM_TIMEOUT" : "NYXBOT_START_TIMEOUT")
          : responded ? "NYXBOT_STREAM_ERROR" : "NYXBOT_UNKNOWN_ERROR",
        engine: "nyxagent", stage: responded ? "stream" : "request", endpoint: `${ROOT}/turns`,
        status: http?.status || (responded ? 200 : undefined),
        upstreamCode: upstreamCode ?? http?.errorCode,
        ...correlation,
        ...(error instanceof AssistantHttpError ? error.correlation : {}),
        ...(traceId ? { traceId } : {}),
        conversationId: adopted ? key : undefined, turnId,
        durationMs: Date.now() - startedAt,
      }, error);
    };
    try {
      const zone = detectedBrowserTimezone();
      const capabilities = ["nyxbot-handoff-v1"];
      if (zone) capabilities.push(`timezone=${zone}`);
      if (options.openWorkspace) {
        const { workspace, item } = options.openWorkspace;
        capabilities.push(`workspace_id=${workspace}`);
        if (item) capabilities.push(`work_item_id=${item}`);
      }
      const response = await subscriptionDeadline(
        assistantHttp(`${ROOT}/turns`, {
          method: "POST",
          body: {
            ...(id
              ? { conversation_id: id }
              : {
                  // Let the server use the agent's configured profile unless the
                  // owner made an explicit model selection for this new thread.
                  ...(!options.agent || options.model ? { model } : {}),
                  ...(options.agent ? { agent_id: options.agent.id } : {}),
                }),
            text,
            ...(options.retryOf ? { retry_of: options.retryOf } : {}),
            ...(options.acknowledgementId ? { acknowledgement_id: options.acknowledgementId } : {}),
            ...(options.attachmentIds?.length ? { attachment_ids: options.attachmentIds } : {}),
          },
          headers: {
            Accept: "text/event-stream",
            "Accept-Language": assistantTitleLanguage(),
            "X-NyxID-Chat-Capabilities": capabilities.join(", "),
          },
          signal: controller.signal,
          creditsDenial: {
            key: `assistant:nyxagent:${key}:${userMessageId}`,
            payer: "self",
          },
          reportErrors: false,
          onError: reportFailure,
        }),
        45_000,
        controller,
      );
      responded = true;
      correlation = responseCorrelation(response);
      traceId = response.headers.get("X-NyxID-Trace-Id");
      this.current(generation);
      const responseId = response.headers.get("X-NyxID-Conversation-Id");
      if (responseId) {
        if (!isNyxAgentConversationId(responseId) || (adopted && responseId !== key)) {
          throw new Error("Assistant conversation mismatch.");
        }
        if (!adopted) {
          this.live.delete(key);
          key = responseId;
          turn.conversation = { ...turn.conversation, id: key };
          this.live.set(key, turn);
          adopted = true;
          onAdopt(key);
          void this.history(key).catch(() => undefined);
        }
      }
      if (!response.body) throw new Error("The assistant returned no stream.");
      const resumeId = response.headers.get("X-NyxID-Turn-Id");
      turn.streamTurnId = resumeId ?? undefined;
      const read = async (body: ReadableStream<Uint8Array>, attempt: AbortController) => {
        const reader = body.getReader();
        const cancel = () => void reader.cancel().catch(() => undefined);
        attempt.signal.addEventListener("abort", cancel, { once: true });
        const decoder = new TextDecoder("utf-8", { fatal: true });
        let buffer = "";
        let total = 0;
        try {
          for (;;) {
            const { done, value } = await subscriptionDeadline(reader.read(), 135_000, attempt);
            this.current(generation);
            if (attempt.signal.aborted) throw attempt.signal.reason;
            if (controller.signal.aborted || this.live.get(key) !== turn) break;
            if (done) break;
            total += value.byteLength;
            if (total > 12 * 1024 * 1024) throw new Error("Assistant response exceeded its limit.");
            buffer += decoder.decode(value, { stream: true });
            const drained = drainDirectSseBuffer(buffer);
            buffer = drained.rest;
            for (const payload of drained.payloads) {
              const event = nyxAgentEventSchema.parse(JSON.parse(payload));
              if (event.cursor <= turn.state.lastCursor) continue;
              if (resumeId && "turn_id" in event && event.turn_id !== resumeId) {
                throw new Error("Assistant turn mismatch.");
              }
              if (event.event === "turn.status") {
                if (turn.streamTurnId && turn.streamTurnId !== event.turn_id) {
                  turn.replyId = undefined;
                  turn.missingReply = undefined;
                  turn.streamBlockId = undefined;
                  turn.recovery = undefined;
                  turn.replyCursor = undefined;
                }
                if (adopted && event.conversation_id !== key) {
                  throw new Error("Assistant conversation mismatch.");
                }
                if (!adopted) {
                  this.live.delete(key);
                  key = event.conversation_id;
                  this.live.set(key, turn);
                  adopted = true;
                  turn.conversation = { ...turn.conversation, id: key };
                  onAdopt(key);
                }
                turn.streamTurnId = event.turn_id;
                if (this.terminalOutcomes.get(key)?.turnId !== event.turn_id) this.terminalOutcomes.delete(key);
                if (event.engine_accepted) this.acceptedTurns.set(key, event.turn_id);
                const accepted = this.acceptedTurns.get(key) === event.turn_id;
                const previous = turn.conversation.active_turn?.turn_id === event.turn_id
                  ? turn.conversation.active_turn : undefined;
                turn.conversation = {
                  ...turn.conversation,
                  active_turn: {
                    turn_id: event.turn_id,
                    started_at: event.started_at ?? previous?.started_at ?? now,
                    activities: previous?.activities ?? [],
                    attachments: previous?.attachments ?? [],
                    waiting_for_capacity: !accepted && (event.waiting_for_capacity ?? false),
                    queued: !accepted && event.status === "waiting" && (event.queued ?? false),
                    capacity_wait_note_origin: !accepted && event.status === "waiting" ? event.capacity_wait_note_origin ?? previous?.capacity_wait_note_origin : null,
                    engine_request_started_at: event.engine_request_started_at ?? previous?.engine_request_started_at,
                    capacity_wait_started_at: event.capacity_wait_started_at ?? previous?.capacity_wait_started_at,
                    capacity_wait_deadline: event.capacity_wait_deadline ?? previous?.capacity_wait_deadline,
                  },
                };
                this.index.set(key, turn.conversation);
              }
              if (!adopted) throw new Error("Assistant did not identify the conversation.");
              const expectedCursor = turn.state.lastCursor + 1;
              const gap = event.cursor > expectedCursor;
              const startsRecovery = gap && !turn.recovery;
              if (gap) {
                if (turn.recovery) {
                  turn.recovery.throughCursor = event.cursor - 1;
                } else {
                  turn.recovery = {
                    firstMissingCursor: expectedCursor, throughCursor: event.cursor - 1, deltas: [], bufferedBytes: 0,
                  };
                }
              }
              if (event.event === "turn.notice" && event.code === "context_reset") {
                turn.resetBeforeMessageId = turn.state.messages.at(-1)?.id;
                this.changed();
                // Fetch the reset timestamp so a prior failed turn keeps its note
                // before this turn's user message; a rebind moves it before the reply.
                void this.history(key).then((refreshed) => {
                  if (generation !== this.generation || this.live.get(key) !== turn) return;
                  if (refreshed?.conversation.context_reset_at) {
                    turn.conversation = refreshed.conversation;
                    const user = [...refreshed.messages]
                      .reverse()
                      .find((message) => message.role === "user" && !message.steering);
                    if (user) {
                      // Optimistic timestamps may predate a reset performed during admission.
                      turn.state = {
                        ...turn.state,
                        messages: turn.state.messages.map((message) =>
                          message.id === userMessageId
                            ? { ...message, created_at: user.created_at }
                            : message,
                        ),
                      };
                      const resetTime = Date.parse(turn.conversation.context_reset_at!);
                      if (Date.parse(user.created_at) > resetTime) {
                        delete turn.resetBeforeMessageId;
                      }
                    }
                  }
                  this.changed();
                }).catch(() => undefined);
              } else if (startsRecovery || (event.event === "turn.notice" && event.code === "image_input_unavailable")) {
                void this.history(key).catch(() => undefined);
              }
              if (event.event === "turn.notice" && event.code === "retrying") {
                turn.retrying = true;
              } else if (event.event !== "turn.notice") {
                turn.retrying = false;
              }
              applyLiveEvent(turn, event);
              if (event.event === "turn.completed") {
                terminal = true;
                turn.terminal = event.status;
                turn.connectLinks = event.turn_metadata?.connect_links;
                if (event.status === "completed") turn.machineHandoff = event.turn_metadata?.machine_handoff;
                this.rememberEndedTurn(key, event.turn_id);
                const history = this.histories.get(key);
                this.terminalOutcomes.set(key, {
                  turnId: event.turn_id,
                  status: event.status === "cancelled" || event.error?.code === "cancelled" ? "stopped"
                    : event.status === "failed" ? "error" : "completed_text",
                });
                turn.conversation = this.withoutEndedTurn(turn.conversation);
                if (history) this.histories.set(key, { ...history, conversation: this.withoutEndedTurn(history.conversation) });
                const indexed = this.index.get(key);
                if (indexed) this.index.set(key, this.withoutEndedTurn(indexed));
                this.changed();
                if (event.status === "failed" && event.error?.code !== "cancelled") {
                  reportFailure(undefined, event.error?.code ?? "other", event.turn_id);
                }
                if (event.status === "failed" && event.error) {
                  onTurnFailed?.(key, event.turn_id, event.error.code);
                }
                break; // A terminal event owns the outcome, including trailing transport cleanup.
              }
              this.changed();
            }
            if (terminal) break;
          }
        } finally {
          attempt.signal.removeEventListener("abort", cancel);
          await reader.cancel().catch(() => undefined);
          reader.releaseLock();
        }
        if (!terminal) {
          throw new Error("The connection was interrupted. The assistant may still be working.");
        }
      };
      await readTurnSubscription(response, {
        signal: controller.signal,
        resumeSignal: () => turn.resumeController.signal,
        position: () => {
          if (!adopted || generation !== this.generation || this.live.get(key) !== turn ||
              turn.settled || turn.terminal ||
              (turn.streamTurnId && turn.streamTurnId !== resumeId)) return undefined;
          return { conversation: key, cursor: turn.recovery ? null : turn.state.lastCursor };
        },
        refresh: () => this.history(key),
        read,
        open: (url, signal) => assistantHttp(url, {
          method: "GET", signal, headers: { Accept: "text/event-stream" }, reportErrors: false,
        }),
      });
    } catch (error) {
      if (terminal) return;
      if (responded && adopted && generation === this.generation && !turn.settled) {
        await this.history(key).catch(() => undefined);
      }
      // After a 2xx the server has stored the message and bound its uploads:
      // every later failure (deadline, size, parse, mismatch, early end) is admitted.
      if (!responded) {
        reportFailure(error);
        throw error;
      }
      // A failed reader can throw a browser's opaque "network error" after
      // admission. Keep that failure distinct from a rejected send, including
      // the admission marker that prevents the composer restoring uploads.
      const failure = new Error(withAssistantTrace(
        "The live reply was interrupted. NyxBot may still be working; check the chat before sending again.",
        traceId,
      ), { cause: error });
      // DOMException.message may be read-only. Preserve cancellation/type
      // classification without mutating errors supplied by the browser.
      if (error instanceof Error) failure.name = error.name;
      interruption = failure;
      streamError = error;
    } finally {
      this.requests.delete(controller);
      if (generation === this.generation && this.live.get(key) === turn) {
        if (adopted) await this.history(key).catch(() => undefined);
      }
      if (generation === this.generation && this.live.get(key) === turn) {
        // Keep text already received if the connection fails between checkpoints.
        const history = this.histories.get(key);
        const activeTurn = history?.conversation.active_turn;
        const reply = turn.state.messages.at(-1);
        if (!terminal && activeTurn && reply?.role === "assistant"
          && activeTurn.turn_id === turn.state.activeTurn?.turnId
          && (turn.replyCursor ?? 0) > (activeTurn.reply?.cursor ?? 0)) {
          const block = reply.blocks[0];
          if (block) activeTurn.reply = { message_id: reply.id, block_id: block.block_id,
            text: reply.blocks.map((row) => row.text).join("\n\n"), cursor: turn.replyCursor! };
        }
        this.live.delete(key);
        if (interruption && !turn.settled) {
          this.interrupted.set(key, { turnId: turn.streamTurnId, message: interruption.message });
        } else {
          this.interrupted.delete(key);
        }
        this.changed();
      }
    }
    // The final refresh can settle after catch's refresh. Do not throw a stale
    // interruption or toast over a reply whose outcome is already recorded.
    if (interruption && turn.settled) {
      if (turn.settled.status === "failed" && turn.settled.error_code !== "cancelled") {
        reportFailure(undefined, turn.settled.error_code ?? "other", turn.settled.turn_id);
      }
      if (turn.settled.status === "failed" && turn.settled.error_code) {
        onTurnFailed?.(key, turn.settled.turn_id, turn.settled.error_code);
      }
    } else if (interruption) {
      reportFailure(streamError);
      throw markAdmitted(interruption);
    }
  }

  /** Retry the failed reply `messageId`. The server fences the calls that
   * failed turn completed and re-attaches its input's uploads (they are
   * already bound, so their ids are never re-sent). */
  private async refreshRecovery(id: string, messageId: string, generation: number) {
    const revision = this.rowRevisions.get(id);
    const source = this.histories.get(id)?.messages.find((message) => message.id === messageId);
    if (!source || source.role !== "assistant" || source.status !== "failed") {
      throw new Error("Failed reply not found. Refresh the conversation.");
    }
    let recovery;
    try {
      recovery = nyxAgentRecoverySchema.parse(
        await assistantJson(`${path(id)}/messages/${encodeURIComponent(messageId)}/recovery`),
      );
    } catch {
      const previous = this.histories.get(id)?.messages.find((message) => message.id === messageId)?.recovery;
      recovery = { status: "review" as const, reason: "status_unavailable", text: previous?.text ?? null,
        attachments: previous?.attachments ?? [] };
    }
    this.current(generation);
    if (this.consumedRetries.get(id)?.has(messageId)) {
      recovery = { ...recovery, status: "review" as const, reason: "already_retried" };
    }
    if (revision !== this.rowRevisions.get(id) ||
      this.histories.get(id)?.messages.find((message) => message.id === messageId) !== source) {
      throw new DOMException("Conversation changed", "AbortError");
    }
    const history = this.histories.get(id);
    if (history && history.messages.some((message) => message.id === messageId)) {
      this.rowRevisions.set(id, (this.rowRevisions.get(id) ?? 0) + 1);
      this.histories.set(id, {
        ...history,
        messages: history.messages.map((message) => message.id === messageId
          ? { ...message, recovery } : message),
      });
      this.changed();
    }
    return recovery;
  }

  async checkRecovery(id: string, messageId: string) {
    return this.refreshRecovery(id, messageId, this.identity());
  }

  private markRecoveryConsumed(id: string, messageId: string, turnId: string) {
    const history = this.histories.get(id);
    if (!history?.messages.some((message) => message.id === messageId && message.turn_id === turnId)) return;
    const consumed = this.consumedRetries.get(id) ?? new Set<string>();
    consumed.add(messageId);
    this.consumedRetries.set(id, consumed);
    this.rowRevisions.set(id, (this.rowRevisions.get(id) ?? 0) + 1);
    this.histories.set(id, { ...history, messages: history.messages.map((message) =>
      message.id === messageId && message.turn_id === turnId
        ? { ...message, recovery: { ...message.recovery, status: "review", reason: "already_retried",
          text: message.recovery?.text ?? null, attachments: message.recovery?.attachments ?? [] } }
        : message),
    });
    this.changed();
  }

  async retry(id: string, messageId: string, onAdopt: (id: string) => void, openWorkspace?: OpenWorkspace) {
    const messages = this.histories.get(id)?.messages ?? [];
    const failed = messages.find(
      (message) => message.id === messageId && message.role === "assistant" && message.status === "failed",
    );
    if (!failed) throw new Error("Failed reply not found. Refresh the conversation.");
    const generation = this.identity();
    const recovery = await this.refreshRecovery(id, messageId, generation);
    const current = this.histories.get(id)?.messages.find((message) => message.id === messageId);
    if (!current || current.status !== "failed" || current.turn_id !== failed.turn_id) {
      throw new DOMException("Conversation changed", "AbortError");
    }
    if (recovery.status !== "available" || recovery.text === null) {
      throw new Error("This reply needs review before another attempt.");
    }
    let admitted = false;
    try {
      const result = await this.send(id, recovery.text, onAdopt, undefined, {
        adoptExisting: true,
        retryOf: failed.turn_id,
        openWorkspace,
      });
      admitted = true;
      return result;
    } catch (error) {
      admitted = isAdmittedSendError(error);
      throw error;
    } finally {
      if (generation === this.generation) {
        if (admitted) this.markRecoveryConsumed(id, messageId, failed.turn_id);
        await this.refreshRecovery(id, messageId, generation).catch(() => undefined);
      }
    }
  }
}

export const nyxAgentTransport = new NyxAgentTransport();

function sameFields(a: ChatMessage, b: ChatMessage): boolean {
  const keys = Object.keys(a) as (keyof ChatMessage)[];
  return keys.length === Object.keys(b).length && keys.every((key) => a[key] === b[key]);
}

function provisionalTitle(text: string): string {
  const line = text.split(/\r?\n/).find((part) => part.trim()) ?? "";
  const clean = line.replace(/\s+/g, " ").trim();
  if ([...clean].length <= 60) return clean || "New chat";
  const prefix = [...clean].slice(0, 60).join("");
  return prefix.includes(" ") ? prefix.slice(0, prefix.lastIndexOf(" ")) : prefix;
}
