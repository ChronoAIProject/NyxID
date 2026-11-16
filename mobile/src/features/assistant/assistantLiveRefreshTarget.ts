import type { AssistantLiveEvent } from "../../lib/api/assistantLiveTransport";

/**
 * Whether a live frame refreshes this conversation's history: a reconnect, a
 * change to the conversation, or a change to one of its skill cards or runs
 * (whose history keeps the highest revision it has seen).
 */
export function refreshesConversation(
  event: AssistantLiveEvent,
  conversationId: string | undefined,
): boolean {
  if (event.type === "ready" || event.type === "resync") return true;
  if (event.type === "conversation") return event.id === conversationId;
  if (event.type === "skill") return event.conversation_id === conversationId;
  return false;
}
