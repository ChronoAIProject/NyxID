import { localizedError } from "../../i18n/localizedError";
import {
  turnEventSchema,
  type AssistantConversation,
  type AssistantTurnEvent,
} from "./assistantTypes";

/** Incremental SSE framing, including split CRLF and multi-line data fields. */
export class AssistantSseDecoder {
  private buffer = "";
  private data: string[] = [];
  private frameSize = 0;

  push(chunk: string): AssistantTurnEvent[] {
    this.buffer += chunk;
    const events: AssistantTurnEvent[] = [];
    for (;;) {
      const index = this.buffer.search(/[\r\n]/);
      if (
        index < 0 ||
        (this.buffer[index] === "\r" && index === this.buffer.length - 1)
      )
        break;
      const line = this.buffer.slice(0, index);
      const length =
        this.buffer[index] === "\r" && this.buffer[index + 1] === "\n" ? 2 : 1;
      this.buffer = this.buffer.slice(index + length);
      this.frameSize += line.length;
      if (this.frameSize > 1024 * 1024)
        throw localizedError("Assistant event exceeded its limit.");
      if (!line) {
        const payload = this.data.join("\n");
        this.data = [];
        this.frameSize = 0;
        if (!payload) continue;
        const parsed: unknown = JSON.parse(payload);
        if (!parsed || typeof parsed !== "object")
          throw localizedError("Invalid assistant event.");
        const name = (parsed as { event?: unknown }).event;
        if (typeof name !== "string")
          throw localizedError("Invalid assistant event.");
        if (!KNOWN_EVENTS.has(name)) continue;
        events.push(turnEventSchema.parse(parsed));
      } else if (line.startsWith("data:")) {
        this.data.push(line.slice(5).replace(/^ /, ""));
      }
    }
    if (this.buffer.length + this.frameSize > 1024 * 1024)
      throw localizedError("Assistant event exceeded its limit.");
    return events;
  }
}
const KNOWN_EVENTS = new Set([
  "turn.status",
  "turn.continuing",
  "turn.notice",
  "message.started",
  "block.started",
  "block.delta",
  "block.completed",
  "message.completed",
  "turn.completed",
]);

type Delta = Extract<AssistantTurnEvent, { event: "block.delta" }>;
type ReplyRecovery = {
  firstMissingCursor: number;
  throughCursor: number;
  blockId?: string;
  missingStart?: boolean;
  deltas?: readonly Delta[];
  bufferedBytes: number;
};

const MAX_WITHHELD_DELTAS = 512;
const MAX_WITHHELD_BYTES = 256 * 1024;
const deltaBytes = (delta: Delta) => 2 * (delta.block_id.length + delta.text.length);

function withholdDelta(recovery: ReplyRecovery, delta: Delta): ReplyRecovery {
  const bufferedBytes = recovery.bufferedBytes + deltaBytes(delta);
  const deltas = recovery.deltas;
  return {
    ...recovery,
    blockId: delta.block_id,
    throughCursor: delta.cursor,
    bufferedBytes,
    // After overflow only a covering checkpoint or full block can restore the reply.
    deltas: deltas && deltas.length < MAX_WITHHELD_DELTAS && bufferedBytes <= MAX_WITHHELD_BYTES
      ? [...deltas, delta] : undefined,
  };
}

export type AssistantLiveReply = {
  cursor: number;
  textCursor?: number;
  recovery?: ReplyRecovery;
  localReplyKey?: string;
  conversationId?: string;
  turnId?: string;
  messageId?: string;
  blocks: { id: string; index: number; text: string }[];
  terminal?: "completed" | "failed" | "cancelled";
  notice?: string;
  noticeCode?: string;
  continuations?: number;
  status?: Extract<AssistantTurnEvent, { event: "turn.status" }>;
  result?: Extract<AssistantTurnEvent, { event: "turn.completed" }>;
};
export const emptyLiveReply = (): AssistantLiveReply => ({
  cursor: 0,
  blocks: [],
});

/** Advance the intact text independently of the SSE reader's high-water mark. */
export function applyAssistantCheckpoint(
  state: AssistantLiveReply,
  turn: AssistantConversation["active_turn"] | undefined,
): AssistantLiveReply {
  const reply = turn?.reply;
  const gap = state.recovery;
  if (!reply || state.terminal || reply.cursor <= (state.textCursor ?? 0)) return state;
  if (state.turnId && turn.turn_id !== state.turnId) return state;
  if (!state.turnId && gap?.blockId !== reply.block_id) return state;
  if (state.messageId && state.messageId !== reply.message_id) return state;
  if (gap?.blockId && gap.blockId !== reply.block_id) return state;
  if (gap && reply.cursor < (gap.deltas ? gap.firstMissingCursor : gap.throughCursor)) return state;
  const block = state.blocks.find((item) => item.id === reply.block_id);
  if (!gap && state.blocks.length && !block) return state;

  let { cursor, text } = reply;
  let recovery: ReplyRecovery | undefined;
  if (gap?.deltas) {
    let consumed = 0;
    let bufferedBytes = gap.bufferedBytes;
    for (const delta of gap.deltas) {
      if (delta.cursor > cursor) {
        if (delta.cursor !== cursor + 1 || delta.block_id !== reply.block_id) break;
        text += delta.text;
        cursor = delta.cursor;
      }
      consumed++;
      bufferedBytes -= deltaBytes(delta);
    }
    if (cursor < gap.throughCursor) {
      recovery = {
        ...gap, firstMissingCursor: cursor + 1, bufferedBytes, missingStart: false,
        deltas: gap.deltas.slice(consumed),
      };
    }
  }
  return {
    ...state,
    turnId: turn.turn_id,
    messageId: reply.message_id,
    cursor: Math.max(state.cursor, cursor),
    textCursor: cursor,
    recovery,
    blocks: block
      ? state.blocks.map((item) => item === block ? { ...item, text } : item)
      : [{ id: reply.block_id, index: 0, text }],
  };
}

/** Completed blocks replace deltas: the server's terminal text is authoritative. */
export function applyAssistantEvent(
  state: AssistantLiveReply,
  event: AssistantTurnEvent,
): AssistantLiveReply {
  if (event.cursor <= state.cursor) return state;
  if (
    event.event === "turn.status" &&
    state.conversationId &&
    event.conversation_id !== state.conversationId
  ) {
    throw localizedError("Assistant conversation mismatch.");
  }
  if ("turn_id" in event && state.turnId && event.turn_id !== state.turnId) {
    throw localizedError("Assistant turn mismatch.");
  }
  const next = { ...state, cursor: event.cursor };
  if (event.cursor > state.cursor + 1) {
    next.recovery = {
      ...(state.recovery ?? {
        firstMissingCursor: state.cursor + 1,
        blockId: state.blocks.at(-1)?.id,
        deltas: [],
        bufferedBytes: 0,
      }),
      throughCursor: event.cursor - 1,
    };
  }
  switch (event.event) {
    case "turn.status":
      return {
        ...next,
        conversationId: event.conversation_id,
        turnId: event.turn_id,
        status: event,
      };
    case "turn.notice":
      return { ...next, notice: event.message, noticeCode: event.code };
    case "turn.continuing":
      return { ...next, turnId: event.turn_id, continuations: event.continuation };
    case "message.started":
      if (state.messageId && state.messageId !== event.message_id)
        throw localizedError("Assistant message mismatch.");
      return { ...next, messageId: event.message_id };
    case "block.started": {
      // If message.started was dropped, the block identifies the missing reply.
      // Wait for its own checkpoint before accepting deltas or an ID change.
      const missingStart = next.recovery && !state.messageId;
      if (
        (!missingStart && event.message_id !== state.messageId) ||
        event.block.block_id !== event.block_id
      )
        throw localizedError("Assistant block identity mismatch.");
      if (state.blocks.some((item) => item.id === event.block_id))
        throw localizedError("Duplicate assistant block.");
      if (missingStart || (next.recovery && !state.turnId)) {
        return {
          ...next,
          messageId: event.message_id,
          recovery: {
            firstMissingCursor: event.cursor,
            throughCursor: event.cursor,
            blockId: event.block_id,
            missingStart,
            deltas: [],
            bufferedBytes: 0,
          },
        };
      }
      return {
        ...next,
        messageId: event.message_id,
        recovery: undefined,
        textCursor: event.cursor,
        blocks: [
          ...state.blocks,
          { id: event.block_id, index: event.index, text: event.block.text },
        ].sort((a, b) => a.index - b.index),
      };
    }
    case "block.delta":
    case "block.completed": {
      if (event.event === "block.delta" && next.recovery)
        return { ...next, recovery: withholdDelta(next.recovery, event) };
      if (
        event.event === "block.completed" &&
        event.block.block_id !== event.block_id
      )
        throw localizedError("Assistant block identity mismatch.");
      if (!state.blocks.some((item) => item.id === event.block_id)) {
        if (next.recovery && event.event === "block.completed" &&
            (!next.recovery.blockId || next.recovery.blockId === event.block_id)) {
          return {
            ...next,
            recovery: undefined,
            textCursor: event.cursor,
            blocks: [{ id: event.block_id, index: 0, text: event.block.text }],
          };
        }
        throw localizedError("Assistant block was not started.");
      }
      return {
        ...next,
        recovery: undefined,
        textCursor: event.cursor,
        blocks: state.blocks.map((item) =>
          item.id === event.block_id
            ? {
                ...item,
                text:
                  event.event === "block.delta"
                    ? item.text + event.text
                    : event.block.text,
              }
            : item,
        ),
      };
    }
    case "turn.completed":
      return { ...next, turnId: event.turn_id, terminal: event.status, result: event };
    case "message.completed":
      if (event.message_id !== state.messageId && (state.messageId || !next.recovery))
        throw localizedError("Assistant message mismatch.");
      return { ...next, messageId: event.message_id };
    default:
      return next;
  }
}

export function liveReplyText(state: AssistantLiveReply): string {
  return state.blocks.map((block) => block.text).join("\n\n");
}
