import { isNyxAgentConversationId } from "./conversation-ids";
import type { AssistantSearch } from "./search";

export type OpenWorkspace = { workspace: string; item?: string };

// A workspace address cannot select a group, guest thread, or chat action.
export function workspaceChatSearch(target: unknown): AssistantSearch | undefined {
  if (typeof target !== "string") return;
  if (target === "setup") return { draft: true, from: "workspaces" };
  if (isNyxAgentConversationId(target)) return { c: target };
  if (/^agent:[\w-]{1,128}$/.test(target)) return { agent: target.slice(6) };
}
