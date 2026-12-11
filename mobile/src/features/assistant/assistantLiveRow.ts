import { findTurnReply, turnReplyKey } from "../../../../shared/assistantReplyIdentity";
import { liveReplyText, type AssistantLiveReply } from "./assistantStream";
import type { AssistantConversation, AssistantMessage } from "./assistantTypes";

type ActiveTurn = NonNullable<AssistantConversation["active_turn"]>;

export function assistantLiveRow(
  conversationId: string | undefined,
  history: readonly AssistantMessage[],
  turn: ActiveTurn | null | undefined,
  live: AssistantLiveReply | undefined,
) {
  const stream = live && (!live.conversationId || live.conversationId === conversationId) ? live : undefined;
  if (stream?.turnId && turn && turn.turn_id !== stream.turnId &&
      findTurnReply(history, stream.turnId, stream.messageId)) return undefined;
  const turnId = stream?.turnId ?? (!stream?.localReplyKey ? turn?.turn_id : undefined);
  if (!stream?.localReplyKey && (!conversationId || !turnId)) return undefined;
  const matchingTurn = turn && turn.turn_id === turnId ? turn : undefined;
  const checkpoint = matchingTurn?.reply;
  const replyId = stream?.messageId ?? checkpoint?.message_id;
  if (findTurnReply(history, turnId, replyId)) return undefined;
  const useCheckpoint = checkpoint && (!stream?.messageId || stream.messageId === checkpoint.message_id) &&
    checkpoint.cursor > (stream?.textCursor ?? 0);
  const renderKey = stream?.localReplyKey ? `assistant-reply:${stream.localReplyKey}` : turnReplyKey(conversationId!, turnId!);
  return {
    renderKey,
    settled: !!stream?.terminal,
    turn: matchingTurn,
    message: {
      id: replyId ?? renderKey,
      seq: 0,
      turn_id: turnId ?? "",
      role: "assistant",
      text: useCheckpoint ? checkpoint.text : stream ? liveReplyText(stream) : "",
      status: "completed",
      error_code: null,
      created_at: matchingTurn?.started_at ?? stream?.status?.started_at ?? "",
      activities: matchingTurn?.activities ?? [],
      attachments: matchingTurn?.attachments ?? [],
      activity_total: matchingTurn?.activity_total,
      continued_after_restart: matchingTurn?.continued_after_restart,
    } satisfies AssistantMessage,
  };
}

export type ReplyRenderIdentity = { key: string; messageId?: string };

export function savedReplyKeys(
  conversationId: string | undefined,
  messages: readonly AssistantMessage[],
  observed: ReadonlyMap<string, ReplyRenderIdentity>,
) {
  const keys = new Map<string, string>();
  if (!conversationId) return keys;
  const byTurn = new Map<string, AssistantMessage[]>();
  for (const row of messages) {
    if (row.role === "assistant" && row.turn_id && !row.voice && row.via !== "voice") {
      const rows = byTurn.get(row.turn_id);
      if (rows) rows.push(row);
      else byTurn.set(row.turn_id, [row]);
    }
  }
  for (const [turnId, rows] of byTurn) {
    const identity = observed.get(turnId);
    const row = findTurnReply(rows, turnId, identity?.messageId);
    if (row) keys.set(row.id, identity?.key ?? turnReplyKey(conversationId, turnId));
  }
  return keys;
}
