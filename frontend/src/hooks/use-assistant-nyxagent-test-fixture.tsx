import { renderHook } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { afterEach, beforeEach, vi } from "vitest";
import { useNyxAgentAssistantChat } from "./use-assistant-nyxagent";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import { useAuthStore } from "@/stores/auth-store";
import type { NyxAgentAcknowledgement, NyxAgentHistory } from "@/schemas/assistant-nyxagent";

export const id = `nyxa-${"a".repeat(32)}`;
export const NYXBOT = "agent-nyxbot";
export const nyxbotRef = { id: NYXBOT, kind: "nyxbot" as const, name: "NyxBot", destroyed: false };
export function agentRow(fields: Record<string, unknown>) {
  return {
    id: NYXBOT, kind: "nyxbot", name: "NyxBot", description: "", specialty: null,
    created_by: "user", status: "idle", services: [], account_read: true,
    pending_requests: [], last_reply: null, home_conversation_id: null, memory_count: 0,
    created_at: "2026-09-17T00:00:00Z", last_active_at: "2026-09-17T00:00:00Z",
    destroyed_at: null, pending_acknowledgements: 0, channels: [],
    ...fields,
  };
}
const limits = {
  skip_destructive_confirmation: false, max_live_subagents: 8,
  max_concurrent_subagent_turns: 3, max_live_subagents_limit: 32,
  max_concurrent_subagent_turns_limit: 8,
};
let agents: ReturnType<typeof agentRow>[];
export function setAgents(rows: ReturnType<typeof agentRow>[]) {
  agents = rows;
}
export const json = (value: unknown) => new Response(JSON.stringify(value));
export let page: NyxAgentHistory;
export let requests: string[];
export let client: QueryClient;

export function wrapper({ children }: { children: ReactNode }) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}

beforeEach(() => {
  useAuthStore.getState().setUser({
    id: "owner",
    email: "owner@example.com",
    display_name: "Owner",
    avatar_url: null,
    email_verified: true,
    mfa_enabled: false,
    is_admin: false,
    is_active: true,
    created_at: "2026-09-17T00:00:00Z",
  });
  nyxAgentTransport.clear();
  requests = [];
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  page = {
    cma_operations: [],
    conversation: {
      id,
      title: "Question",
      model: "nyxagent/chat",
      role: "orchestrator",
      agent: nyxbotRef,
      pending_events: 0,
      channel: null,
      created_at: "2026-09-17T00:00:00Z",
      last_message_at: "2026-09-17T00:00:00Z",
      message_count: 1,
      pending_acknowledgements: 0,
      active_turn: { turn_id: "turn", started_at: "2026-09-17T00:00:00Z", activities: [], attachments: [] },
      context_reset_at: null,
    },
    messages: [{
      id: "user",
      turn_id: "turn",
      seq: 1,
      role: "user",
      text: "Question",
      status: "completed",
      error_code: null,
      created_at: "2026-09-17T00:00:00Z",
      activities: [], attachments: [],
    }],
    before_seq: null,
    acknowledgements: [],
    approvals: [],
    waiting: [],
  };
  agents = [agentRow({})];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    requests.push(`${init.method} ${endpoint}`);
    if (endpoint.endsWith("/models")) return json([{ id: "nyxagent/chat", label: "chat" }]);
    if (endpoint.startsWith("/assistant/nyxagent/agents")) return json({ agents, limits });
    if (endpoint.includes(`/conversations/${id}`)) {
      if (init.method === "PATCH") {
        page.conversation.title = "Renamed";
        return json(page.conversation);
      }
      if (init.method === "DELETE") return new Response(null, { status: 204 });
      return json(page);
    }
    return json({ conversations: [page.conversation], next_cursor: null });
  };
});

afterEach(() => {
  client.clear();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.getState().setUser(null);
  vi.restoreAllMocks();
  vi.useRealTimers();
});

export function decisionNavigationFixture(running: boolean, destinationStatus?: number, destinationRunning = false) {
  const second = `nyxa-${"b".repeat(32)}`;
  const third = `nyxa-${"c".repeat(32)}`;
  const activeTurn = page.conversation.active_turn;
  if (!running) page.conversation.active_turn = null;
  page.conversation.pending_acknowledgements = 1;
  const card = {
    id: "12345678-1234-4123-8123-123456789012",
    kind: "action" as const, status: "pending" as const, summary: "Update ledger",
    decider: "user" as const, decided_by: null, reason: null,
    service_slug: "sheets", service_name: "Sheets", tool_name: "sheets_update_values",
    created_at: "2026-09-17T00:00:00Z", decided_at: null,
    expires_at: "2099-09-17T00:15:00Z",
  };
  page.acknowledgements = [card];
  let resolveDecision!: (response: Response) => void;
  const response = new Promise<Response>((resolve) => { resolveDecision = resolve; });
  const mock = globalThis.__nyxidAssistantHttpMock!;
  globalThis.__nyxidAssistantHttpMock = (request) => {
    if (request.endpoint.endsWith(`/acknowledgements/${card.id}`)) {
      requests.push(`${request.init.method} ${request.endpoint}`);
      return response;
    }
    if ([second, third].some((id) => request.endpoint.includes(`/conversations/${id}`))) {
      requests.push(`${request.init.method} ${request.endpoint}`);
      if (destinationStatus) return new Response(null, { status: destinationStatus });
      return json({
        ...page, acknowledgements: [],
        conversation: { ...page.conversation, id: request.endpoint.includes(second) ? second : third, active_turn: destinationRunning ? activeTurn : null },
      });
    }
    return mock(request);
  };
  const adopted = vi.fn();
  const hook = renderHook(
    ({ selected, enabled }: { selected: string; enabled: boolean }) => useNyxAgentAssistantChat({
      selectedConversationId: selected, enabled, onConversationAdopted: adopted,
    }),
    { wrapper, initialProps: { selected: id, enabled: true } },
  );
  return {
    ...hook, second, third, card, adopted,
    resolve: (choice: "allow" | "deny" = "allow", fields: Partial<NyxAgentAcknowledgement> = {}) => {
      const row: NyxAgentAcknowledgement = {
        ...card, status: choice === "allow" ? "allowed" : "denied", decided_by: "user", ...fields,
      };
      page.acknowledgements = page.acknowledgements.map((ack) => ack.id === card.id ? row : ack);
      resolveDecision(json(row));
    },
  };
}
