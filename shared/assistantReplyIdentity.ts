/**
 * The caller supplies rows from one conversation. A reply ID breaks ties
 * within a turn. A single ordinary reply also matches across an ID change.
 */
export function findTurnReply<Row extends {
  role: string;
  turn_id: string;
  id: string;
  voice?: unknown;
  via?: string | null;
}>(rows: readonly Row[], turnId: string | undefined, replyId?: string): Row | undefined {
  if (!turnId) return;
  const candidates = rows.filter((row) =>
    row.role === "assistant" && row.turn_id === turnId && !row.voice && row.via !== "voice");
  return candidates.find((row) => row.id === replyId) ??
    (candidates.length === 1 ? candidates[0] : undefined);
}

export function turnReplyKey(conversationId: string, turnId: string): string {
  return `assistant-reply:${conversationId}:${turnId}`;
}
