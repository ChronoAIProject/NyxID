import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ApprovalsView } from "./approvals-view";
import { api } from "@/lib/api-client";
import { ApprovalCard } from "@/components/assistant/blocks/approval-card";
import { ChatActorControls } from "@/components/assistant/chat-actor-controls";
import { useNyxAgentAssistantChat } from "@/hooks/use-assistant-nyxagent";
import { nyxBotQueryKeys } from "@/hooks/use-nyxbot-agents";
import { nyxAgentLiveRefresh, useNyxAgentLive } from "@/hooks/use-nyxagent-live";
import {
  createChatActorProjection,
  decodeActorFrame,
  reduceActorFrame,
} from "@/lib/assistant/chat-actor-state";
import {
  parseNyxAgentLiveEvent,
  resetNyxAgentLiveForTests,
} from "@/lib/assistant/nyxagent-live";
import { nyxAgentTransport } from "@/lib/assistant/nyxagent-transport";
import type { NyxAgentHistory } from "@/schemas/assistant-nyxagent";
import { useAuthStore } from "@/stores/auth-store";
import type { ApprovalCardContentBlock } from "@/types/assistant";

vi.mock("@tanstack/react-router", async (original) => ({
  ...await original<typeof import("@tanstack/react-router")>(),
  Link: ({ children, to }: { children: ReactNode; to: string }) => <a href={to}>{children}</a>,
}));

const NOW = Date.parse("2026-12-07T10:00:00.000Z");
const SPREADSHEET_ID = "1BxiMVs0XRA5nFMdKvBdBZjgmUUqptlbs74OgvE2upms";
const RAW_SHEETS_REQUEST =
  `PUT /v4/spreadsheets/${SPREADSHEET_ID}/values/%27%E8%B4%B9%E7%94%A8%27%21L5%3AP5`;
const CONV_ID = `nyxa-${"b".repeat(32)}`;
const NYXBOT_ID = "agent-nyxbot";

const actorCallbacks = {
  actionOverrides: new Map(),
  onResolveInput: vi.fn(),
  onResolveApproval: vi.fn(),
  onResolvePlan: vi.fn(),
  onStop: vi.fn(),
  onControlStep: vi.fn(),
  onActionProgress: vi.fn(),
  onBlockAction: vi.fn(),
  onResolveAction: vi.fn(),
};

function addActorApproval(
  projection: ReturnType<typeof createChatActorProjection>,
  seq: number,
  id: string,
  message: string,
) {
  return reduceActorFrame(
    projection,
    decodeActorFrame({
      sequence: seq,
      custom: {
        name: "nyxid.approval.request",
        payload: {
          approvalRequestId: id,
          toolName: "sheets.update",
          serviceSlug: "google-drive",
          expiresAt: "2099-08-08T01:00:00Z",
          message,
        },
      },
    }),
  );
}

function resolveActorApproval(
  projection: ReturnType<typeof createChatActorProjection>,
  seq: number,
  id: string,
  outcome: "accepted" | "rejected" | "expired",
) {
  return reduceActorFrame(
    projection,
    decodeActorFrame({
      sequence: seq,
      custom: {
        name: "nyxid.approval.changed",
        payload: {
          approvalRequestId: id,
          outcome,
          approved: outcome === "accepted",
        },
      },
    }),
  );
}

function makeHistory(approvals: NyxAgentHistory["approvals"]): NyxAgentHistory {
  return {
    cma_operations: [],
    conversation: {
      id: CONV_ID,
      title: "Expense sheet",
      model: "nyxagent/chat",
      role: "orchestrator",
      agent: { id: NYXBOT_ID, kind: "nyxbot", name: "NyxBot", destroyed: false },
      pending_events: 0,
      channel: null,
      created_at: "2026-12-07T09:59:00Z",
      last_message_at: "2026-12-07T09:59:30Z",
      message_count: 1,
      pending_acknowledgements: 0,
      active_turn: null,
      context_reset_at: null,
    },
    messages: [
      {
        id: "msg-1",
        turn_id: "turn-1",
        seq: 1,
        role: "user",
        text: "Update the expense sheet",
        status: "completed",
        error_code: null,
        created_at: "2026-12-07T09:59:00Z",
        activities: [],
        attachments: [],
      },
    ],
    before_seq: null,
    acknowledgements: [],
    approvals,
    waiting: [],
  };
}

function agentListPayload() {
  return {
    agents: [
      {
        id: NYXBOT_ID,
        kind: "nyxbot",
        name: "NyxBot",
        description: "",
        specialty: null,
        created_by: "user",
        status: "idle",
        services: [],
        account_read: true,
        pending_requests: [],
        last_reply: null,
        home_conversation_id: null,
        memory_count: 0,
        created_at: "2026-12-07T09:00:00Z",
        last_active_at: "2026-12-07T09:59:00Z",
        destroyed_at: null,
        pending_acknowledgements: 0,
        channels: [],
      },
    ],
    limits: {
      skip_destructive_confirmation: false,
      max_live_subagents: 8,
      max_concurrent_subagent_turns: 3,
      max_live_subagents_limit: 32,
      max_concurrent_subagent_turns_limit: 8,
    },
  };
}

function jsonResponse(value: unknown) {
  return new Response(JSON.stringify(value), {
    headers: { "content-type": "application/json" },
  });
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
    created_at: "2026-12-07T09:00:00Z",
  });
  nyxAgentTransport.clear();
  resetNyxAgentLiveForTests();
});

afterEach(() => {
  cleanup();
  nyxAgentTransport.clear();
  resetNyxAgentLiveForTests();
  globalThis.__nyxidAssistantHttpMock = undefined;
  useAuthStore.getState().setUser(null);
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe("issue #3211: approval card settling, plain-language display, and live sync", () => {
  it("removes decided approvals from ChatActorControls while keeping multiple pending approvals active", () => {
    let projection = createChatActorProjection("nyxid-chat-3211");
    projection.stateVersion = 10;
    projection = addActorApproval(projection, 1, "req-1", "First write");
    projection = addActorApproval(projection, 2, "req-2", "Second write");
    projection = addActorApproval(projection, 3, "req-3", "Third write");
    projection = addActorApproval(projection, 4, "req-4", "Fourth write");
    projection = addActorApproval(projection, 5, "req-5", "Fifth write");

    // Decide three approvals across approved/denied/expired while leaving two pending.
    projection = resolveActorApproval(projection, 6, "req-1", "accepted");
    projection = resolveActorApproval(projection, 7, "req-2", "rejected");
    projection = resolveActorApproval(projection, 8, "req-3", "expired");

    render(
      <ChatActorControls projection={projection} disabled={false} {...actorCallbacks} />,
    );

    // Decided approvals must leave the pinned controls area rather than stacking.
    expect(screen.queryByText("Approved")).toBeNull();
    expect(screen.queryByText("Request denied")).toBeNull();
    expect(screen.queryByText("Request expired")).toBeNull();
    expect(screen.queryByText("First write")).toBeNull();
    expect(screen.queryByText("Second write")).toBeNull();
    expect(screen.queryByText("Third write")).toBeNull();

    // Multiple remaining pending approvals keep working normally.
    expect(screen.getByText("Fourth write")).toBeVisible();
    expect(screen.getByText("Fifth write")).toBeVisible();
    expect(screen.getAllByRole("button", { name: "Approve" })).toHaveLength(2);
    expect(screen.getAllByRole("button", { name: "Deny" })).toHaveLength(2);
  });

  it("renders a decided approval as one compact transcript line with plain language and raw request under Details", () => {
    const block = {
      type: "approval_card" as const,
      block_id: "approval-decided-1",
      approval_request_id: "req-decided-1",
      body: `Google Drive: ${RAW_SHEETS_REQUEST}`,
      service_slug: "google-drive",
      service_name: "Google Drive",
      presentation: {
        operation: "Update spreadsheet values",
        target: "'费用'!L5:P5",
        raw_request: RAW_SHEETS_REQUEST,
      },
      agent_key_prefix: "nyxid_ag_...1234",
      approval_mode: "per_request" as const,
      grant_duration_sec: null,
      expires_at: new Date(NOW + 600_000).toISOString(),
      decision: "approved" as const,
      decision_channel: "web" as const,
    } as ApprovalCardContentBlock;

    const { container } = render(
      <ApprovalCard
        block={block}
        onDecide={vi.fn()}
        reviewPath="/assistant/approvals"
      />,
    );

    // Compact transcript status line — not a large boxed approval card.
    const status = screen.getByRole("status");
    expect(status).toHaveTextContent("Approved");
    expect(status).toHaveTextContent("Google Drive");
    expect(status).toHaveTextContent("Update spreadsheet values");
    expect(status).toHaveTextContent("'费用'!L5:P5");
    expect(container.querySelector("section.bg-box")).toBeNull();
    expect(container.querySelector("section.rounded-xl")).toBeNull();

    // Raw HTTP method/path and spreadsheet ID stay tucked behind a closed Details disclosure.
    const details = container.querySelector("details");
    expect(details).not.toBeNull();
    expect(details).not.toHaveAttribute("open");
    const summary = details!.querySelector("summary");
    expect(summary).toHaveTextContent("Details");

    // Headline text outside <details> must not leak raw spreadsheet ID or encoded path.
    const clone = status.cloneNode(true) as HTMLElement;
    clone.querySelectorAll("details").forEach((el) => el.remove());
    expect(clone.textContent).not.toContain(SPREADSHEET_ID);
    expect(clone.textContent).not.toContain("/v4/spreadsheets/");

    // Expanding Details reveals the raw request.
    fireEvent.click(summary!);
    expect(details).toHaveTextContent(RAW_SHEETS_REQUEST);
  });

  it("leads pending approval cards with plain language, hides raw path under Details, and labels agent notes as secondary", () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);

    const block = {
      type: "approval_card" as const,
      block_id: "approval-pending-1",
      approval_request_id: "req-pending-1",
      body: `Google Drive: ${RAW_SHEETS_REQUEST}`,
      service_slug: "google-drive",
      service_name: "Google Drive",
      presentation: {
        operation: "Update spreadsheet values",
        target: "'费用'!L5:P5",
        raw_request: RAW_SHEETS_REQUEST,
        agent_note: "Fill May reimbursement row",
      },
      agent_key_prefix: "nyxid_ag_...1234",
      approval_mode: "per_request" as const,
      grant_duration_sec: null,
      expires_at: new Date(NOW + 120_000).toISOString(),
      decision: null,
      decision_channel: null,
    } as ApprovalCardContentBlock;

    const { container } = render(<ApprovalCard block={block} onDecide={vi.fn()} />);

    const card = container.querySelector("section");
    expect(card).not.toBeNull();

    // Primary line leads with trusted service + catalog operation + decoded target.
    expect(screen.getByText(/Google Drive.*Update spreadsheet values.*'费用'!L5:P5/)).toBeVisible();

    // Raw path and opaque spreadsheet ID stay inside a collapsed Details disclosure.
    const details = card!.querySelector("details");
    expect(details).not.toBeNull();
    expect(details).not.toHaveAttribute("open");
    expect(details!.querySelector("summary")).toHaveTextContent("Details");
    expect(details).toHaveTextContent(RAW_SHEETS_REQUEST);

    const visibleWithoutDetails = card!.cloneNode(true) as HTMLElement;
    visibleWithoutDetails.querySelectorAll("details").forEach((el) => el.remove());
    expect(visibleWithoutDetails.textContent).not.toContain(SPREADSHEET_ID);
    expect(visibleWithoutDetails.textContent).not.toContain("/v4/spreadsheets/");

    // Agent note is explicitly labeled as secondary agent-supplied context.
    expect(screen.getByText("Agent's note")).toBeVisible();
    expect(screen.getByText("Fill May reimbursement row")).toBeVisible();
  });

  it("polls and settles a pending approval added via transport even when React Query data had none", async () => {
    vi.useFakeTimers();
    vi.setSystemTime(NOW);

    let serverApprovals: NyxAgentHistory["approvals"] = [];
    let historyCalls = 0;

    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/models")) return jsonResponse([{ id: "nyxagent/chat", label: "chat" }]);
      if (endpoint.startsWith("/assistant/nyxagent/agents")) return jsonResponse(agentListPayload());
      if (endpoint.includes(`/conversations/${CONV_ID}`)) {
        historyCalls += 1;
        return jsonResponse(makeHistory(serverApprovals));
      }
      return jsonResponse({ conversations: [makeHistory(serverApprovals).conversation], next_cursor: null });
    };

    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    );

    const { result, unmount } = renderHook(
      () =>
        useNyxAgentAssistantChat({
          selectedConversationId: CONV_ID,
          onConversationAdopted: vi.fn(),
        }),
      { wrapper },
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(historyCalls).toBeGreaterThanOrEqual(1);
    expect(result.current.approvals).toHaveLength(0);

    // Simulate a pending approval arriving via nyxAgentTransport.history() directly
    // (the path nyxAgentTransport.send() takes without updating React Query's query.state.data).
    serverApprovals = [
      {
        id: "req-stale-1",
        service_slug: "google-drive",
        service_name: "Google Drive",
        summary: RAW_SHEETS_REQUEST,
        status: "pending",
        approval_mode: "per_request",
        agent_key_prefix: "nyxid_ag_...1234",
        created_at: new Date(NOW).toISOString(),
        expires_at: new Date(NOW + 120_000).toISOString(),
      },
    ];
    await act(async () => {
      await nyxAgentTransport.history(CONV_ID, undefined, null);
    });
    expect(result.current.approvals[0]?.status).toBe("pending");

    // Now the approval is decided outside this tab (e.g. Telegram/mobile/Approvals page).
    serverApprovals = [{ ...serverApprovals[0]!, status: "approved" }];

    await act(async () => {
      await vi.advanceTimersByTimeAsync(4_500);
    });

    expect(result.current.approvals[0]?.status).toBe("approved");
    unmount();
    client.clear();
  });

  it("refreshes approvals and active thread on live 'approvals' events even if a history read is mid-flight", async () => {
    const parsed = parseNyxAgentLiveEvent('{"type":"approvals"}');
    expect(parsed).toEqual({ type: "approvals" });

    const refresh = nyxAgentLiveRefresh("owner", parsed!, new Map());
    expect(refresh.now).toContainEqual(["assistant", "nyxagent", "owner", "action-cards"]);
    expect(refresh.now.some((key) => key[0] === "approvals")).toBe(true);
    expect(refresh.now.some((key) => key[0] === "assistant" && key[1] === "nyxagent")).toBe(true);

    // Now verify an event arriving while a pre-decision history fetch is mid-flight
    // triggers a follow-up fetch once the in-flight promise settles.
    const encoder = new TextEncoder();
    let sseController!: ReadableStreamDefaultController<Uint8Array>;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint === "/assistant/nyxagent/live") {
        return new Response(
          new ReadableStream<Uint8Array>({
            start(controller) {
              sseController = controller;
              controller.enqueue(encoder.encode('data: {"type":"ready"}\n\n'));
            },
          }),
          { headers: { "content-type": "text/event-stream" } },
        );
      }
      return jsonResponse({});
    };

    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    );

    let resolveFirstFetch!: (value: string) => void;
    let fetches = 0;
    const historyKey = [...nyxBotQueryKeys.history("owner", CONV_ID), null];
    const queryFn = () => {
      fetches += 1;
      if (fetches === 1) {
        return new Promise<string>((resolve) => {
          resolveFirstFetch = resolve;
        });
      }
      return Promise.resolve("approved");
    };

    const firstRead = client.fetchQuery({ queryKey: historyKey, queryFn });
    // Keep an active observer on the query so invalidateQueries refetches it.
    const unsubscribe = client.getQueryCache().subscribe(() => undefined);
    const { unmount } = renderHook(() => {
      useNyxAgentLive(true);
    }, { wrapper });

    // Create a live observer so the query is active.
    const { QueryObserver } = await import("@tanstack/react-query");
    const observer = new QueryObserver(client, {
      queryKey: historyKey,
      queryFn,
    });
    const stopObserver = observer.subscribe(() => undefined);

    await waitFor(() => expect(sseController).toBeDefined());
    expect(fetches).toBe(1);

    // SSE delivers the approval update WHILE fetch #1 is still in flight.
    sseController.enqueue(encoder.encode('data: {"type":"approvals"}\n\n'));
    await new Promise((resolve) => setTimeout(resolve, 250));

    // Fetch #1 now completes with stale pre-decision data.
    resolveFirstFetch("pending");
    await firstRead;

    // A follow-up fetch MUST run after fetch #1 settles so the decided status lands.
    await waitFor(() => expect(fetches).toBeGreaterThanOrEqual(2), { timeout: 2000 });
    expect(client.getQueryData(historyKey)).toBe("approved");

    stopObserver?.();
    unsubscribe();
    unmount();
    client.clear();
  });

  it("commits a local approval decision immediately and fences an in-flight pre-decision poll even if refresh fails", async () => {
    let releaseStalePoll: (() => void) | undefined;
    let historyCalls = 0;

    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/models")) return jsonResponse([{ id: "nyxagent/chat", label: "chat" }]);
      if (endpoint.startsWith("/assistant/nyxagent/agents")) return jsonResponse(agentListPayload());
      if (endpoint.includes(`/conversations/${CONV_ID}`)) {
        historyCalls += 1;
        const pendingSnapshot = makeHistory([
          {
            id: "req-race-1",
            service_slug: "google-drive",
            service_name: "Google Drive",
            summary: RAW_SHEETS_REQUEST,
            status: "pending",
            approval_mode: "per_request",
            agent_key_prefix: "nyxid_ag_...1234",
            created_at: new Date(NOW).toISOString(),
            expires_at: new Date(NOW + 120_000).toISOString(),
          },
        ]);
        if (historyCalls === 2) {
          return new Promise<Response>((resolve) => {
            releaseStalePoll = () => resolve(jsonResponse(pendingSnapshot));
          });
        }
        if (historyCalls >= 3) {
          // Simulate transient network failure on the follow-up history refresh.
          return new Response(JSON.stringify({ message: "Temporary error" }), {
            status: 503,
            headers: { "content-type": "application/json" },
          });
        }
        return jsonResponse(pendingSnapshot);
      }
      return jsonResponse({ conversations: [makeHistory([]).conversation], next_cursor: null });
    };

    // Intercept apiClient.post("/approvals/requests/.../decide").
    const originalFetch = globalThis.fetch;
    vi.spyOn(globalThis, "fetch").mockImplementation(async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      if (url.includes("/approvals/requests/req-race-1/decide")) {
        return jsonResponse({ id: "req-race-1", status: "approved" });
      }
      return originalFetch(input, init);
    });

    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    );

    const { result, unmount } = renderHook(
      () =>
        useNyxAgentAssistantChat({
          selectedConversationId: CONV_ID,
          onConversationAdopted: vi.fn(),
        }),
      { wrapper },
    );

    await waitFor(() => expect(result.current.approvals[0]?.status).toBe("pending"));

    // Start a slow history poll that captured the pre-decision "pending" snapshot.
    const stalePoll = nyxAgentTransport.history(CONV_ID, undefined, null);
    await waitFor(() => expect(releaseStalePoll).toBeDefined());

    // User clicks Approve; decideApproval commits while the slow poll is still in flight
    // and the follow-up history GET transiently returns 503.
    await act(async () => {
      await result.current.decideApproval("req-race-1", true);
    });
    expect(result.current.approvals[0]?.status).toBe("approved");

    // The slow pre-decision poll now finishes — it must NOT revert the card back to "pending".
    await act(async () => {
      releaseStalePoll!();
      await stalePoll;
    });
    expect(result.current.approvals[0]?.status).toBe("approved");

    unmount();
    client.clear();
  });
});

it.each(["proven-unsent-v1", "ambiguous-v1", "partial-v1", "marked-v2"] as const)(
  "refreshes the open Approvals view and thread across %s delivery with a history read in flight",
  async (delivery) => {
    const encoder = new TextEncoder();
    let stream!: ReadableStreamDefaultController<Uint8Array>;
    let holdNext = false;
    let release!: () => void;
    let historyReads = 0;
    let row: NyxAgentHistory["approvals"][number] = {
      id: "owner-chat-review", service_slug: "api-feishu", service_name: "Feishu",
      summary: "PUT /bitable/record", status: "pending", approval_mode: "per_request",
      agent_key_prefix: "nyxid_ag_1234", created_at: new Date().toISOString(),
      expires_at: new Date(Date.now() + 120_000).toISOString(),
      decision_destination: "originating_owner_chat",
      presentation: { operation: "Update ledger record", target: "Merchant ledger" },
    };
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint === "/assistant/nyxagent/live") return new Response(new ReadableStream<Uint8Array>({
        start(controller) { stream = controller; },
      }), { headers: { "content-type": "text/event-stream" } });
      if (endpoint.endsWith("/models")) return jsonResponse([{ id: "nyxagent/chat", label: "chat" }]);
      if (endpoint.startsWith("/assistant/nyxagent/agents")) return jsonResponse(agentListPayload());
      if (endpoint.includes(`/conversations/${CONV_ID}`)) {
        historyReads += 1;
        const snapshot = makeHistory([structuredClone(row)]);
        if (holdNext) {
          holdNext = false;
          return new Promise<Response>((resolve) => { release = () => resolve(jsonResponse(snapshot)); });
        }
        return jsonResponse(snapshot);
      }
      return jsonResponse({ conversations: [makeHistory([]).conversation], next_cursor: null });
    };
    vi.spyOn(api, "get").mockImplementation(async <T,>(url: string): Promise<T> => {
      if (url.startsWith("/approvals/requests")) return {
        requests: [{ ...row, requester_type: "api_key", requester_label: "accountant",
          operation_summary: row.summary, action_description: row.summary, decided_at: null, decision_channel: null }],
        total: 1, page: 1, per_page: 50,
      } as T;
      if (url.startsWith("/approvals/service-configs")) return { configs: [] } as T;
      if (url.startsWith("/user-services")) return { services: [] } as T;
      return { grant_expiry_days: 7 } as T;
    });
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    function OpenThread() {
      const chat = useNyxAgentAssistantChat({ selectedConversationId: CONV_ID, onConversationAdopted: vi.fn() });
      return <section data-testid="open-thread">{chat.approvals.map((approval) => <ApprovalCard key={approval.id} block={{
        type: "approval_card", block_id: approval.id, approval_request_id: approval.id,
        body: approval.summary, service_slug: approval.service_slug, service_name: approval.service_name,
        presentation: approval.presentation ?? undefined, decision_destination: approval.decision_destination,
        agent_key_prefix: approval.agent_key_prefix, approval_mode: approval.approval_mode,
        grant_duration_sec: null, expires_at: approval.expires_at, decision: null, decision_channel: null,
      }} onDecide={vi.fn()} />)}</section>;
    }
    const view = render(<QueryClientProvider client={client}>
      <section data-testid="open-approvals"><ApprovalsView /></section><OpenThread />
    </QueryClientProvider>);
    const thread = within(screen.getByTestId("open-thread"));
    const list = within(screen.getByTestId("open-approvals"));
    await waitFor(() => {
      expect(thread.getByText("Decide in the original owner chat")).toBeVisible();
      expect(list.getByText("Decide in the original owner chat")).toBeVisible();
      expect(stream).toBeDefined();
    });
    holdNext = true;
    const staleRead = client.refetchQueries({ queryKey: nyxBotQueryKeys.history("owner", CONV_ID) });
    await waitFor(() => expect(release).toBeDefined());
    const readsBeforeEvent = historyReads;
    if (delivery === "proven-unsent-v1") row = { ...row, decision_destination: undefined };
    stream.enqueue(encoder.encode('data: {"type":"approvals"}\n\n'));
    // The invalidation sees the outstanding snapshot and schedules a follow-up.
    await act(async () => { await new Promise((resolve) => setTimeout(resolve, 250)); });
    await act(async () => { release(); await staleRead; });
    await waitFor(() => expect(historyReads).toBeGreaterThan(readsBeforeEvent));
    if (delivery === "proven-unsent-v1") {
      await waitFor(() => {
        expect(thread.queryByText("Decide in the original owner chat")).toBeNull();
        expect(list.queryByText("Decide in the original owner chat")).toBeNull();
        expect(thread.getByRole("button", { name: "Approve" })).toBeEnabled();
        expect(list.getByRole("button", { name: "Approve" })).toBeEnabled();
      });
    } else {
      expect(thread.getByText("Decide in the original owner chat")).toBeVisible();
      expect(list.getByText("Decide in the original owner chat")).toBeVisible();
      expect(screen.queryByRole("button", { name: /Approve|Deny|Request again/ })).toBeNull();
    }
    view.unmount();
    client.clear();
  },
);
