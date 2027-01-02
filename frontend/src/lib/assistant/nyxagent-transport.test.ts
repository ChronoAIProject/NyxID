import { longTranscriptPageSize, longTranscriptSize, transcriptFixtureText } from "../../../../shared/assistantStreamingFixtures";
import retryHistory from "./__fixtures__/retry-duplicate-history.json";
import { useAssistantPinsStore } from "@/stores/assistant-pins-store";
import { act, fireEvent } from "@testing-library/react";
import { HISTORY_UNAVAILABLE } from "@/schemas/assistant-history-compat";
import { createElement } from "react";
import { capture } from "@/lib/telemetry";
import { appI18n } from "@/i18n/instance";
import cn from "@/i18n/locales/app/zh-CN";
import tw from "@/i18n/locales/app/zh-TW";

vi.mock("@/lib/telemetry", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/telemetry")>(),
  capture: vi.fn(),
}));
import { render, screen } from "@testing-library/react";
import { ChatMessageList } from "@/components/assistant/chat-message";
import { nyxAgentHistorySchema } from "@/schemas/assistant-nyxagent";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { NyxAgentTransport, CONTEXT_RESET_NOTICE, storedError, contextResetCopy } from "./nyxagent-transport";
import { transitionAssistantIdentity } from "./identity";
import { assistantChatSurface } from "./conversation-ids";
import type { NyxAgentConversation, NyxAgentHistory } from "@/schemas/assistant-nyxagent";
import { nyxAgentMessageSchema } from "@/schemas/assistant-nyxagent";
import { isAdmittedSendError } from "./send-admission";
import { applyDirectTurnEvent, type DirectTurnState } from "./direct-transport";

const id = `nyxa-${"1".repeat(32)}`;
const other = `nyxa-${"2".repeat(32)}`;
const start = "2026-09-17T00:00:00Z";
const reset = "2026-09-17T00:00:01Z";
const afterReset = "2026-09-17T00:00:02Z";

it.each([
  ["turn_lost", "interrupted"], ["assistant_unavailable", "could not complete"],
  ["guest_model_route_required", "can't answer right now"],
  ["internal_error", "NyxBot hit an internal error on this turn. Check which actions completed before retrying."],
  ["first_byte_timeout", "did not start"], ["invalid_stream", "ended unexpectedly"],
  ["output_too_large", "response limit"], ["nyxid_error", "authorize"],
  ["stale_response", "context changed"], ["context_unavailable", "could not be restored"],
  ["some_upstream_code", "could not complete"], ["queue_timeout", "was not started"],
])("maps %s to actionable copy", (code, text) => {
  expect(storedError(code)).toContain(text);
});

it("maps an unknown raw upstream code to specific recoverable copy", () => {
  expect(storedError("provider_rate_limited")).toContain("could not complete");
});

it("keeps a persisted diagnostic detail visible after reload", () => {
  const parsed = nyxAgentMessageSchema.parse({
    id: "failed", seq: 2, turn_id: "turn-1", role: "assistant", text: "",
    status: "failed", error_code: "turn_lost", created_at: start,
    activities: [], attachments: [],
    error_detail: { stage: "lease", http_status: 502, upstream_request_id: "req-1", response_id: "resp-1", continuations: 2, turn_id: "turn-1", occurred_at: start },
  });
  expect(parsed.error_detail?.turn_id).toBe("turn-1");
  expect(parsed.error_detail?.upstream_request_id).toBe("req-1");
});

it.each([["guest_media_turn", "The assistant context was refreshed to keep guest attachments limited to their own turn."], ["turn_failed", CONTEXT_RESET_NOTICE], ["stopped", "The turn was stopped, so the assistant continues in a fresh context with a recap. Check what the stopped turn finished before rerunning it."], ["credential_replaced", "The assistant's key was replaced, so it continues in a fresh context with a recap of this chat."], ["user_reset", "You reset the working context."]])("explains reset reason %s", (reason, text) => {
  expect(contextResetCopy(reason)).toBe(text);
  expect(contextResetCopy(reason)).not.toContain("decided cards were preserved");
});

function conversation(key = id): NyxAgentConversation {
  return {
    id: key,
    title: "Question",
    model: "nyxagent/chat",
    role: "orchestrator",
    agent: null,
    pending_events: 0,
    channel: null,
    created_at: start,
    last_message_at: start,
    message_count: 2,
    pending_acknowledgements: 0,
    active_turn: null,
    context_reset_at: null,
  };
}

function history(): NyxAgentHistory {
  return {
    cma_operations: [],
    conversation: conversation(),
    messages: [
      {
        id: "u",
        seq: 1,
        turn_id: "turn",
        role: "user",
        text: "Question",
        status: "completed",
        error_code: null,
        created_at: start,
        activities: [],
        attachments: [],
      },
      {
        id: "a",
        seq: 2,
        turn_id: "turn",
        role: "assistant",
        text: "Answer 界",
        status: "completed",
        error_code: null,
        created_at: afterReset,
        activities: [],
        attachments: [],
      },
    ],
    before_seq: null,
    acknowledgements: [],
    approvals: [],
    waiting: [],
  };
}

const json = (value: unknown, status = 200) =>
  new Response(JSON.stringify(value), {
    status,
    headers: { "content-type": "application/json" },
  });

function stream(): Response {
  const events = [
    {
      event: "turn.status",
      conversation_id: id,
      turn_id: "turn",
      status: "running",
    },
    { event: "message.started", message_id: "a", role: "assistant" },
    {
      event: "block.started",
      block_id: "b",
      message_id: "a",
      index: 0,
      block: { type: "text", block_id: "b", text: "" },
    },
    {
      event: "turn.notice",
      code: "context_reset",
      message: "ignore upstream text",
    },
    { event: "block.delta", block_id: "b", text: "Answer 界" },
    {
      event: "block.completed",
      block_id: "b",
      block: { type: "text", block_id: "b", text: "Answer 界" },
    },
    { event: "message.completed", message_id: "a" },
    {
      event: "turn.completed",
      turn_id: "turn",
      status: "completed",
      error: null,
    },
  ];
  const bytes = new TextEncoder().encode(
    events
      .map(
        (event, i) =>
          `data: ${JSON.stringify({ ...event, cursor: i + 1 })}\r\n\r\n`,
      )
      .join(""),
  );
  let cursor = 0;
  return new Response(
    new ReadableStream({
      pull(controller) {
        if (cursor === bytes.length) {
          controller.close();
          return;
        }
        controller.enqueue(bytes.slice(cursor, ++cursor));
      },
    }),
    { headers: { "content-type": "text/event-stream" } },
  );
}

beforeEach(() => {
  vi.mocked(capture).mockReset();
  transitionAssistantIdentity(null);
  transitionAssistantIdentity("owner");
});

afterEach(() => {
  globalThis.__nyxidAssistantHttpMock = undefined;
  transitionAssistantIdentity(null);
  vi.restoreAllMocks();
});

describe("NyxAgent server-backed transport", () => {
  it("keeps a hidden review accessible only by its direct link", async () => {
    const page = history();
    page.conversation = { ...page.conversation, model: "", workspace_review: true };
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id, undefined, "12345678-1234-4123-8123-123456789012");
    expect(transport.getConversation(id)?.workspace_review).toBe(true);
    expect(transport.getConversations()).toEqual([]);
  });

  it("continues the accepted reply at its last cursor without resending the turn", async () => {
    const frames = (await stream().text()).trim().split("\r\n\r\n");
    const headers = { "content-type": "text/event-stream", "X-NyxID-Turn-Id": "turn" };
    const calls: string[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      if (endpoint.endsWith("/turns") || endpoint.includes("/events?")) {
        calls.push(`${init.method} ${endpoint}`);
        const part = endpoint.endsWith("/turns") ? frames.slice(0, 3) : frames.slice(3);
        return new Response(part.join("\r\n\r\n") + "\r\n\r\n", { headers });
      }
      return json(history());
    };
    const transport = new NyxAgentTransport();
    await transport.send(id, "Question", vi.fn());
    expect(calls).toEqual([
      "POST /assistant/nyxagent/turns",
      `GET /assistant/nyxagent/conversations/${id}/turns/turn/events?after_cursor=3`,
    ]);
    expect(transport.session(id).messages.filter((m) => m.content === "Answer 界")).toHaveLength(1);
  });

  it.each([
    ["en", "Waiting for you on Lab", "Paused while you control Lab"],
    ["zh-CN", "正在等待你操作 Lab", "你正在控制 Lab，任务已暂停"],
    ["zh-TW", "正在等待你操作 Lab", "你正在控制 Lab，工作已暫停"],
  ])("shows neutral machine hand-offs in %s after reload", async (locale, waiting, paused) => {
    if (locale !== "en") appI18n.addResourceBundle(locale, "app", locale === "zh-CN" ? cn : tw, true, true);
    await appI18n.changeLanguage(locale);
    try {
      for (const requested of [true, false]) {
        const page = history();
        const turn_metadata = { machine_handoff: { machine: "Lab", requested } };
        globalThis.__nyxidAssistantHttpMock = () => json({
          ...page, messages: [page.messages[0], { ...page.messages[1], turn_metadata }],
        });
        const transport = new NyxAgentTransport();
        await transport.history(id);
        const messages = transport.session(id).messages;
        expect(messages.filter(m => m.role === "system")).toMatchObject([
          { content: requested ? waiting : paused, status: "complete" },
        ]);
        expect(messages.at(-2)).toMatchObject({ role: "assistant", status: "complete" });
        const view = render(createElement(ChatMessageList, { session: transport.session(id), bottomInset: 0 }));
        expect(screen.getByRole("note")).toHaveTextContent(requested ? waiting : paused);
        view.unmount();
      }
    } finally {
      await appI18n.changeLanguage("en");
    }
  });

  it("shows one restart notice after reconnecting to a running or settled reply", async () => {
    const page = history();
    const answer = page.messages.pop()!;
    page.conversation.active_turn = {
      turn_id: answer.turn_id, started_at: start, activities: [], attachments: [], continued_after_restart: true,
    };
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    for (const settled of [false, false, true]) {
      if (settled) {
        page.conversation.active_turn = null;
        page.messages.push({ ...answer, continued_after_restart: true });
      }
      const transport = new NyxAgentTransport();
      await transport.history(id);
      const session = transport.session(id);
      const view = render(createElement(ChatMessageList, { session, bottomInset: 0 }));
      expect(screen.getAllByText("Continued after a restart.")).toHaveLength(1);
      view.unmount();
    }
  });

  it("keeps workspace request metadata through history and ignores invalid references", async () => {
    const key = "1".repeat(26);
    const ask = { workspace: `wsp_${key}`, ask: `ask_${key}`, kind: "question", count: 1,
      question: "Where?", title: "Studio", sender: "Rae", shortened: false };
    const page = history();
    page.messages = [ask, { ...ask, ask: "bad&item=other" }].map((workspace_ask, i) =>
      nyxAgentMessageSchema.parse({
        id: `event-${i}`, seq: i + 1, turn_id: `turn-${i}`, role: "event",
        origin: "event", text: "Legacy question", status: "completed", error_code: null,
        created_at: start, activities: [], attachments: [], turn_metadata: { workspace_ask },
      }));
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const messages = transport.session(id).messages;
    expect(messages[0]?.workspaceAsk).toEqual(ask);
    expect(messages[1]?.workspaceAsk).toBeUndefined();
    expect(messages[1]?.content).toBe("Legacy question");
  });

  it("renders a shielded voice link publication as a completed message without pending UI", async () => {
    const page = history();
    const link = "https://nyxid.ai/connect/bot/nyx_bcl_example";
    page.messages = [nyxAgentMessageSchema.parse({
      id: "published-link", seq: 3, turn_id: "hidden-turn", role: "assistant",
      text: `<${link}>`, status: "completed", execution_pending: true, via: "voice",
      error_code: null, created_at: start, activities: [], attachments: [],
    })];
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const session = transport.session(id);
    expect(transport.isRunning(id)).toBe(false);
    expect(session.messages).toHaveLength(1);
    expect(session.messages[0]).toMatchObject({
      id: "published-link", status: "complete", content: `<${link}>`,
    });
    expect(session.messages[0]?.queued).toBeFalsy();
    const { container } = render(createElement(ChatMessageList, { session, bottomInset: 0 }));
    expect(screen.getByRole("link", { name: link })).toHaveAttribute("href", link);
    expect(screen.getByRole("button", { name: "Copy message" })).toBeVisible();
    expect(screen.queryByRole("status")).not.toBeInTheDocument();
    expect(container.querySelector(".animate-spin")).toBeNull();
    expect(container).not.toHaveTextContent(/Queued|Waiting for|Working|Thinking/);
  });

  it("keeps CMA status independent of the completed reply, refreshes it, and restores it after reload", async () => {
    const page = history();
    page.cma_operations = [{
      id: "watch-1", turn_id: "turn", kind: "cma_response", operation_id: "resp_agt_test_1",
      agent_id: "agt_test", idempotency_key: "request-1", status: "in_progress", phase: null,
      state: "waiting", reason: null, monitor_name: "NyxBot", created_at: start, checked_at: afterReset,
      cma_url: "https://bot.chrono-ai.fun/agents/agt_test",
    }];
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const reply = transport.session(id).messages.find((message) => message.id === "a");
    expect(reply?.status).toBe("complete");
    expect(transport.session(id).cmaOperations?.[0]?.status).toBe("in_progress");
    await transport.history(id);
    expect(transport.session(id).messages.find((message) => message.id === "a")).toBe(reply);
    // The latest page no longer contains the original reply, but the thread's
    // operation snapshot must still settle its preview card independently.
    page.messages = [];
    page.cma_operations[0] = { ...page.cma_operations[0]!, state: "delivered", reason: "completed", status: "completed" };
    await transport.history(id);
    expect(transport.session(id).cmaOperations?.[0]?.status).toBe("completed");
    expect(transport.session(id).messages.find((message) => message.id === "a")).toBe(reply);
    const restored = new NyxAgentTransport();
    await restored.history(id);
    expect(restored.session(id).messages).toHaveLength(0);
    expect(restored.session(id).cmaOperations).toEqual(page.cma_operations);
    page.cma_operations = [];
    await transport.history(id);
    expect(transport.session(id).cmaOperations).toEqual([]);
    const ordinary = new NyxAgentTransport();
    await ordinary.history(id);
    expect(ordinary.session(id).cmaOperations).toEqual([]);
  });
  it("does not let a late older page overwrite a newer CMA snapshot", async () => {
    const page = history();
    const pending = {
      id: "watch-race", turn_id: "turn", kind: "cma_response" as const,
      operation_id: "rsp-race", agent_id: "agt_test", idempotency_key: "request-race",
      status: "in_progress", phase: null, state: "waiting", reason: null,
      monitor_name: "NyxBot", created_at: start, checked_at: afterReset,
    };
    page.cma_operations = [pending];
    let finishOlder!: (response: Response) => void;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.includes("before_seq=")
      ? new Promise<Response>((resolve) => { finishOlder = resolve; })
      : json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const older = transport.history(id, 2);
    page.cma_operations = [{ ...pending, status: "completed", state: "delivered", reason: "completed" }];
    await transport.history(id);
    const oldPage = history();
    oldPage.cma_operations = [pending];
    finishOlder(json(oldPage));
    await older;
    expect(transport.session(id).cmaOperations?.[0]?.status).toBe("completed");
  });

  it("keeps stopped replies visibly stopped with a cancellation code", async () => {
    globalThis.__nyxidAssistantHttpMock = () =>
      json({
        conversation: conversation(),
        messages: [
          {
            id: "stopped",
            seq: 1,
            turn_id: "t",
            role: "assistant",
            text: "Partial",
            status: "failed",
            error_code: "cancelled",
            created_at: start,
            activities: [],
            attachments: [],
          },
        ],
        before_seq: null,
        acknowledgements: [],
        approvals: [],
        waiting: [],
      });
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const message = transport.session(id).messages[0];
    expect(message).toBeDefined();
    if (!message) throw new Error("stopped reply was not loaded");
    expect(message.status).toBe("stopped");
    expect(message.errorCode).toBe("cancelled");
    expect(message.error).toBeUndefined();
  });
  it("marks cancelled transport replies ineligible for feedback", async () => {
    globalThis.__nyxidAssistantHttpMock = () =>
      json({
        conversation: conversation(),
        messages: [
          {
            id: "stopped",
            seq: 1,
            turn_id: "t",
            role: "assistant",
            text: "Partial",
            status: "failed",
            error_code: "cancelled",
            created_at: start,
            activities: [],
            attachments: [],
          },
        ],
        before_seq: null,
        acknowledgements: [],
        approvals: [],
        waiting: [],
      });
    const transport = new NyxAgentTransport();
    await transport.history(id);
    expect(transport.session(id).messages[0]?.errorCode).toBe("cancelled");
  });
  it("retries the clicked failed reply without re-sending its bound uploads", async () => {
    const message = (overrides: Record<string, unknown>) => ({
      status: "completed",
      error_code: null,
      created_at: start,
      activities: [],
      attachments: [],
      ...overrides,
    });
    const transcript = {
      conversation: conversation(),
      messages: [
        message({
          id: "u1", seq: 1, turn_id: "t1", role: "user", text: "Send the brief",
          attachments: [{ id: "att-1", label: "brief.txt", content_type: "text/plain", size: 9 }],
        }),
        message({ id: "f1", seq: 2, turn_id: "t1", role: "assistant", text: "", status: "failed", error_code: "idle_timeout" }),
        message({ id: "u2", seq: 3, turn_id: "t2", role: "user", text: "Newer request" }),
        message({ id: "f2", seq: 4, turn_id: "t2", role: "assistant", text: "", status: "failed", error_code: "turn_lost" }),
      ],
      before_seq: null,
      acknowledgements: [],
      approvals: [],
      waiting: [],
    };
    const bodies: Record<string, unknown>[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      if (endpoint.endsWith("/messages/f1/recovery")) return json({
        status: "available", reason: "available", text: "Send the brief",
        attachments: ["brief.txt"],
      });
      if (endpoint.endsWith("/turns")) {
        bodies.push(JSON.parse(String(init.body)));
        return stream();
      }
      return json(transcript);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    await transport.retry(id, "f1", () => undefined);
    expect(bodies).toEqual([{ conversation_id: id, text: "Send the brief", retry_of: "t1" }]);
    await expect(transport.retry(id, "u2", () => undefined)).rejects.toThrow(
      "Failed reply not found",
    );
  });
  it("checks a temporarily unavailable paginated attachment-only retry before sending", async () => {
    const transcript = history();
    transcript.messages = [{
      id: "old-failed", seq: 1, turn_id: "old-turn", role: "assistant", text: "",
      status: "failed", error_code: "turn_lost", created_at: start,
      activities: [], attachments: [],
      recovery: { status: "review", reason: "turn_active", text: "", attachments: ["scan.pdf"] },
    }];
    let checks = 0;
    const bodies: Record<string, unknown>[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      if (endpoint.endsWith("/messages/old-failed/recovery")) {
        checks += 1;
        return checks === 1 ? json({ error: "temporarily unavailable" }, 503)
          : json({ status: "available", reason: "available", text: "", attachments: ["scan.pdf"] });
      }
      if (endpoint.endsWith("/turns")) {
        bodies.push(JSON.parse(String(init.body)));
        return stream();
      }
      return json(transcript);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    expect((await transport.checkRecovery(id, "old-failed")).reason).toBe("status_unavailable");
    expect(transport.session(id).messages.find((message) => message.id === "old-failed")?.recovery?.reason)
      .toBe("status_unavailable");
    expect((await transport.checkRecovery(id, "old-failed")).status).toBe("available");
    await transport.retry(id, "old-failed", () => undefined);
    expect(bodies).toEqual([{ conversation_id: id, text: "", retry_of: "old-turn" }]);
  });
  it("does not turn an admitted retry into an error when final recovery refresh races history", async () => {
    const oldPage = history();
    oldPage.messages = [{ id: "failed", seq: 1, turn_id: "old-turn", role: "assistant",
      text: "", status: "failed", error_code: "turn_lost", created_at: start,
      activities: [], attachments: [], recovery: { status: "available", reason: "available",
        text: "restore", attachments: [] } }];
    const newest = history();
    newest.messages = Array.from({ length: 100 }, (_, index) => ({
      id: `new-${index}`, seq: 101 + index, turn_id: `new-turn-${index}`, role: "user",
      text: "newer", status: "completed", error_code: null, created_at: start,
      activities: [], attachments: [],
    }));
    newest.before_seq = 100;
    let checks = 0;
    let finalStarted: () => void = () => undefined;
    const started = new Promise<void>((resolve) => { finalStarted = resolve; });
    let resolveFinal: (response: Response) => void = () => undefined;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/messages/failed/recovery")) {
        checks += 1;
        if (checks === 1) return json({ status: "available", reason: "available", text: "restore", attachments: [] });
        return new Promise<Response>((resolve) => { resolveFinal = resolve; finalStarted(); });
      }
      if (endpoint.endsWith("/turns")) return stream();
      return json(endpoint.includes("before_seq=100") ? oldPage : newest);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    await transport.history(id, 100);
    const attempt = transport.retry(id, "failed", () => undefined);
    await started;
    await transport.history(id);
    resolveFinal(json({ status: "available", reason: "available", text: "restore", attachments: [] }));
    await expect(attempt).resolves.toBeUndefined();
    expect(transport.session(id).messages[0]?.recovery?.reason).toBe("already_retried");
  });
  it("reconciles an admission rejection through the clicked reply without resending", async () => {
    const transcript = history();
    transcript.messages = [{ id: "failed", seq: 1, turn_id: "old-turn", role: "assistant",
      text: "", status: "failed", error_code: "turn_lost", created_at: start,
      activities: [], attachments: [], recovery: { status: "available", reason: "available",
        text: "restore", attachments: ["old.txt"] } }];
    let checks = 0;
    let posts = 0;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/messages/failed/recovery")) {
        checks += 1;
        return json(checks === 1
          ? { status: "available", reason: "available", text: "restore", attachments: ["old.txt"] }
          : { status: "review", reason: "attachment_expired", text: "restore", attachments: ["old.txt"] });
      }
      if (endpoint.endsWith("/turns")) {
        posts += 1;
        return json({ error: "attachment_expired" }, 410);
      }
      return json(transcript);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    await expect(transport.retry(id, "failed", () => undefined)).rejects.toThrow();
    expect(posts).toBe(1);
    expect(checks).toBe(2);
    expect(transport.session(id).messages[0]?.recovery?.reason).toBe("attachment_expired");
  });
  it("retains a linked card during internal refresh and pagination, then clears its scope", async () => {
    const card = "12345678-1234-4123-8123-1234567890ab";
    const requests: string[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      requests.push(endpoint);
      const page = history();
      if (endpoint.includes(`card=${card}`)) {
        page.acknowledgements = [{
          id: card, kind: "action", status: "expired", summary: "Review old draft",
          decider: "user", decided_by: null, reason: null, service_slug: null,
          service_name: null, tool_name: null, created_at: start,
          decided_at: null, expires_at: start,
        }];
      }
      return json(page);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id, undefined, card);
    await transport.history(id);
    const older = await transport.history(id, 2);
    expect(older.acknowledgements.map((row) => row.id)).toEqual([card]);
    expect(requests.slice(0, 3).every((endpoint) => endpoint.includes(`card=${card}`))).toBe(true);
    await transport.history(id, undefined, null);
    await transport.history(id);
    expect(requests.slice(3).every((endpoint) => !endpoint.includes("card="))).toBe(true);
    await transport.history(id, undefined, card);
    transport.clear();
    await transport.history(id);
    expect(requests.at(-1)).not.toContain("card=");
  });

  it("rejects a delayed refresh after the selected review card changes", async () => {
    let finishOld!: (response: Response) => void;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) =>
      endpoint.includes("card=old")
        ? new Promise<Response>((resolve) => { finishOld = resolve; })
        : json(history());
    const transport = new NyxAgentTransport();
    const old = transport.history(id, undefined, "old");
    const rejected = expect(old).rejects.toMatchObject({ name: "AbortError" });
    await transport.history(id, undefined, "new");
    finishOld(json(history()));
    await rejected;
    await transport.history(id);
  });

  it.each([false, true])("loads a linked card with older-replica fallback=%s", async (oldReplica) => {
    const card = "12345678-1234-4123-8123-1234567890ab";
    const requests: string[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      requests.push(endpoint);
      if (oldReplica && endpoint.includes("&card=")) return json({ message: "Unknown field card" }, 400);
      return json(history());
    };
    const transport = new NyxAgentTransport();
    const page = await transport.history(id, undefined, card);
    expect(page.conversation.id).toBe(id);
    expect(requests[0]).toContain(`&card=${card}`);
    expect(requests).toHaveLength(oldReplica ? 2 : 1);
    if (oldReplica) expect(requests[1]).not.toContain("&card=");
  });

  it("adopts server identity, decodes fragmented SSE and a live inline notice, then reads history", async () => {
    const requests: { endpoint: string; body?: BodyInit | null }[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      requests.push({ endpoint, body: init.body });
      if (endpoint.endsWith("/turns")) return stream();
      if (endpoint.includes(`/conversations/${id}`)) {
        const page = history();
        page.conversation.context_reset_at = reset;
        return json(page);
      }
      return json({ conversations: [conversation()], next_cursor: null });
    };
    const transport = new NyxAgentTransport();
    const adopted = vi.fn();
    let sawLiveNotice = false;
    transport.subscribe(() => {
      if (transport.isRunning(id)) {
        sawLiveNotice ||= transport
          .session(id)
          .messages.some((m) => m.role === "system");
      }
    });
    transport.setModel("nyxagent/research");
    await transport.send(undefined, "Question", adopted);
    expect(adopted).toHaveBeenCalledExactlyOnceWith(id);
    expect(sawLiveNotice).toBe(true);
    const messages = transport.session(id).messages;
    expect(messages.map((m) => m.role)).toEqual([
      "user",
      "system",
      "assistant",
    ]);
    expect(messages[1]?.content).toBe(CONTEXT_RESET_NOTICE);
    expect(messages.at(-1)?.content).toBe("Answer 界");
    expect(transport.isRunning(id)).toBe(false);
    expect(JSON.parse(String(requests[0]?.body))).toEqual({
      text: "Question",
      model: "nyxagent/research",
    });
    expect(requests.filter((r) => r.endpoint.endsWith("/turns"))).toHaveLength(
      1,
    );
  });

  it.each([false, true])(
    "places one reset note after the failed reply (next turn present: %s)",
    async (nextTurn) => {
      const page = history();
      page.conversation.context_reset_at = reset;
      page.messages[1] = {
        ...page.messages[1]!,
        created_at: reset,
        status: "failed",
        error_code: "cancelled",
      };
      if (nextTurn) {
        page.messages.push({
          ...page.messages[0]!,
          id: "next-user",
          seq: 3,
          text: "Next",
          created_at: afterReset,
        });
      }
      globalThis.__nyxidAssistantHttpMock = () => json(page);
      const transport = new NyxAgentTransport();
      await transport.history(id);
      await transport.history(id);
      const messages = transport.session(id).messages;
      expect(messages.filter((m) => m.role === "system")).toHaveLength(1);
      expect(messages[2]?.content).toBe(CONTEXT_RESET_NOTICE);
      expect(messages[1]?.id).toBe("a");
      if (nextTurn) expect(messages[3]?.id).toBe("next-user");
      else expect(messages.at(-1)?.role).toBe("system");
    },
  );

  it("moves the single note to the latest reset before a rebound reply", async () => {
    const page = history();
    page.conversation.context_reset_at = start;
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    page.conversation.context_reset_at = reset;
    await transport.history(id);
    expect(transport.session(id).messages.map((m) => m.role)).toEqual([
      "user",
      "system",
      "assistant",
    ]);
  });

  it("drains index pages and merges transcript pages without duplicating a poll", async () => {
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.includes(`/conversations/${id}`)) {
        const page = history();
        if (endpoint.includes("before_seq")) {
          page.messages = [page.messages[0]!];
        } else {
          page.messages = [page.messages[1]!];
          page.before_seq = 2;
        }
        return json(page);
      }
      return endpoint.includes("cursor=")
        ? json({ conversations: [conversation(other)], next_cursor: null })
        : json({ conversations: [conversation()], next_cursor: "next page" });
    };
    const transport = new NyxAgentTransport();
    expect(await transport.list()).toHaveLength(2);
    await transport.history(id);
    await transport.history(id, 2);
    await transport.history(id);
    expect(transport.getHistory(id)?.messages.map((m) => m.seq)).toEqual([
      1, 2,
    ]);
    expect(transport.getHistory(id)?.before_seq).toBeNull();
  });

  it("keeps each row's server time through a reload and an earlier page", async () => {
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      const page = history();
      if (endpoint.includes("before_seq")) {
        page.messages = [page.messages[0]!];
      } else {
        page.messages = [page.messages[1]!];
        page.before_seq = 2;
      }
      return json(page);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    await transport.history(id, 2);
    expect(transport.session(id).messages.map((m) => [m.id, m.timestamp])).toEqual([
      ["u", Date.parse(start)],
      ["a", Date.parse(afterReset)],
    ]);
  });

  it("reuses unchanged rows across reads and identical refreshes, so only changed rows re-render", async () => {
    let page = history();
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const first = transport.session(id).messages;
    expect(transport.session(id).messages).toEqual(first);
    expect(transport.session(id).messages[0]).toBe(first[0]);
    await transport.history(id);
    const refreshed = transport.session(id).messages;
    expect(refreshed[0]).toBe(first[0]);
    expect(refreshed[1]).toBe(first[1]);
    page = history();
    page.messages[1] = { ...page.messages[1]!, text: "Edited" };
    await transport.history(id);
    const edited = transport.session(id).messages;
    expect(edited[0]).toBe(first[0]);
    expect(edited[1]).not.toBe(first[1]);
    expect(edited[1]!.content).toBe("Edited");
  });

  it("changes only the message that owns a streamed block", () => {
    const settled = {
      id: "u", role: "user" as const, schema_version: 1 as const, created_at: start,
      blocks: [{ type: "text" as const, block_id: "u", text: "Question" }],
    };
    const state: DirectTurnState = {
      lastCursor: 3,
      activeTurn: null,
      messages: [settled, {
        id: "a", role: "assistant", schema_version: 1, created_at: start,
        blocks: [{ type: "text", block_id: "b", text: "An" }],
      }],
    };
    const delta = applyDirectTurnEvent(state, { event: "block.delta", cursor: 4, block_id: "b", text: "swer" });
    expect(delta.messages[0]).toBe(settled);
    expect(delta.messages[1]!.blocks[0]!.text).toBe("Answer");
    const completed = applyDirectTurnEvent(delta, {
      event: "block.completed", cursor: 5, block_id: "b", block: { type: "text", block_id: "b", text: "Answer!" },
    });
    expect(completed.messages[0]).toBe(settled);
    expect(completed.messages[1]!.blocks[0]!.text).toBe("Answer!");
    const reset = applyDirectTurnEvent(completed, {
      event: "block.completed", cursor: 6, block_id: "b", block: { type: "text", block_id: "b", text: "" },
    });
    expect(reset.messages[1]!.blocks[0]!.text).toBe("");
    const retry = applyDirectTurnEvent(reset, { event: "block.delta", cursor: 7, block_id: "b", text: "Retry" });
    expect(retry.messages[1]!.blocks[0]!.text).toBe("Retry");
  });

  it("marks messages the user wrote in a chat app with its platform", async () => {
    globalThis.__nyxidAssistantHttpMock = () => {
      const page = history();
      page.messages = [
        { ...page.messages[0]!, via: "telegram" },
        page.messages[1]!,
      ];
      return json(page);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    expect(
      transport.session(id).messages.map((message) => message.via ?? null),
    ).toEqual(["telegram", null]);
  });

  it("surfaces stable HTTP errors without treating them as an expired login", async () => {
    globalThis.__nyxidAssistantHttpMock = () =>
      json(
        {
          error: "turn_active",
          error_code: 12100,
          message: "A turn is already active",
        },
        409,
      );
    const transport = new NyxAgentTransport();
    await expect(transport.send(id, "Question", vi.fn())).rejects.toMatchObject(
      {
      status: 409,
      message: "A turn is already active",
      },
    );
    expect(transport.isRunning(id)).toBe(false);
  });

  it("reloads an active turn without resending and uses the owner-only stop endpoint", async () => {
    const requests: string[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      requests.push(`${init.method} ${endpoint}`);
      if (endpoint.endsWith("/stop"))
        return new Response(null, { status: 204 });
      const page = history();
      page.messages.pop();
      page.conversation.active_turn = {
        turn_id: "running",
        started_at: start,
        activities: [
          {
            id: "t1",
            label: "nyx__search_tools",
            status: "completed",
            started_at: start,
            ended_at: reset,
          },
          {
            id: "t2",
            label: "github__list_issues",
            status: "running",
            started_at: reset,
            ended_at: null,
          },
        ],
        attachments: [
          {
            id: "img-1",
            content_type: "image/jpeg",
            size: 10,
            label: "lobby-camera__snapshot",
            origin: "tool",
            image_input: "unavailable",
            image_input_reason: "image_input_unsupported",
          },
        ],
      };
      return json(page);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    expect(transport.isRunning(id)).toBe(true);
    const session = transport.session(id);
    expect(session.status).toBe("streaming");
    // Tool activity recorded on the live turn is shown on the streaming placeholder.
    expect(session.messages.at(-1)?.toolCalls).toEqual([
      {
        id: "t1",
        name: "nyx__search_tools",
        status: "done",
        startedAt: Date.parse(start),
        finishedAt: Date.parse(reset),
      },
      {
        id: "t2",
        name: "github__list_issues",
        status: "running",
        startedAt: Date.parse(reset),
        finishedAt: undefined,
      },
    ]);
    // Images a tool returned during the live turn show on the streaming placeholder.
    expect(session.messages.at(-1)?.images).toEqual([
      {
        id: "img-1",
        endpoint: `/assistant/nyxagent/conversations/${id}/attachments/img-1`,
        contentType: "image/jpeg",
        label: "lobby-camera__snapshot",
        origin: "tool",
        imageInput: "unavailable",
        imageInputReason: "image_input_unsupported",
      },
    ]);
    await transport.stop(id);
    expect(requests).toHaveLength(2);
    expect(requests[1]).toBe(
      `POST /assistant/nyxagent/conversations/${id}/stop`,
    );
  });

  it("clears identity caches and rejects late results for the previous owner", async () => {
    let resolve!: (value: Response) => void;
    globalThis.__nyxidAssistantHttpMock = () =>
      new Promise<Response>((done) => {
        resolve = done;
      });
    const transport = new NyxAgentTransport();
    const pending = transport.list();
    transitionAssistantIdentity("other-owner");
    resolve(json({ conversations: [conversation()], next_cursor: null }));
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
    expect(transport.getConversations()).toEqual([]);
    expect(transport.getModel()).toBe("nyxagent/chat");
  });

  it("renames and deletes through HTTP and evicts deleted transcript state", async () => {
    useAssistantPinsStore.getState().bindAccount("owner");
    useAssistantPinsStore.getState().toggle("owner", id);
    globalThis.__nyxidAssistantHttpMock = ({ init }) => {
      if (init.method === "DELETE") return new Response(null, { status: 204 });
      if (init.method === "PATCH")
        return json({ ...conversation(), title: "Renamed" });
      return json(history());
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    await transport.rename(id, "Renamed");
    expect(transport.session(id).title).toBe("Renamed");
    await transport.delete(id);
    expect(useAssistantPinsStore.getState().ids).not.toContain(id);
    expect(transport.getHistory(id)).toBeUndefined();
    expect(transport.getConversations()).toEqual([]);
  });

  it("retains the conversation pin when its DELETE fails", async () => {
    useAssistantPinsStore.getState().bindAccount("owner");
    useAssistantPinsStore.getState().toggle("owner", id);
    globalThis.__nyxidAssistantHttpMock = () => new Response(null, { status: 503 });
    await expect(new NyxAgentTransport().delete(id)).rejects.toThrow();
    expect(useAssistantPinsStore.getState().ids).toContain(id);
    useAssistantPinsStore.getState().bindAccount(null);
  });

  it("rejects malformed SSE and never automatically retries a submitted message", async () => {
    let turns = 0;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/turns")) {
        turns++;
        return new Response("data: broken\n\n");
      }
      return json({ conversations: [], next_cursor: null });
    };
    await expect(
      new NyxAgentTransport().send(undefined, "Question", vi.fn()),
    ).rejects.toThrow();
    expect(turns).toBe(1);
  });

  it("a stalled subscription refreshes history without sending Stop or replaying the turn", async () => {
    vi.useFakeTimers();
    const requests: string[] = [];
    const cancelled = vi.fn();
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      requests.push(endpoint);
      if (endpoint.endsWith("/turns")) {
        return new Response(
          new ReadableStream({
            start(controller) {
              const event = {
                event: "turn.status",
                cursor: 1,
                conversation_id: id,
                turn_id: "turn",
                status: "running",
              };
              controller.enqueue(
                new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`),
              );
            },
            cancel: cancelled,
          }),
        );
      }
      const page = history();
      page.conversation.active_turn = {
        turn_id: "turn",
        started_at: start,
        activities: [],
        attachments: [],
      };
      page.messages = page.messages.filter((message) => message.role !== "assistant");
      return endpoint.includes(`/conversations/${id}`)
        ? json(page)
        : json({ conversations: [page.conversation], next_cursor: null });
    };
    try {
      const transport = new NyxAgentTransport();
      const pending = transport.send(id, "Question", vi.fn());
      const rejected = expect(pending).rejects.toThrow(
        "live reply was interrupted",
      );
      await vi.advanceTimersByTimeAsync(135_001);
      await rejected;
      expect(cancelled).toHaveBeenCalledOnce();
      expect(transport.isRunning(id)).toBe(true);
      expect(requests.filter((path) => path.endsWith("/turns"))).toHaveLength(
        1,
      );
      expect(requests.some((path) => path.endsWith("/stop"))).toBe(false);
      expect(capture).toHaveBeenCalledExactlyOnceWith({ name: "nyxbot.error", props: expect.objectContaining({
        error_code: "NYXBOT_STREAM_TIMEOUT", engine: "nyxagent", stage: "stream", http_status: 200,
      }) });
    } finally {
      vi.useRealTimers();
    }
  });

  it("late index and history reads cannot resurrect a deleted row", async () => {
    const transport = new NyxAgentTransport();
    globalThis.__nyxidAssistantHttpMock = () => json(history());
    await transport.history(id);
    let resolveIndex!: (value: Response) => void;
    let resolveHistory!: (value: Response) => void;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      if (init.method === "DELETE") return new Response(null, { status: 204 });
      return new Promise<Response>((done) => {
        if (endpoint.includes(`/conversations/${id}`)) resolveHistory = done;
        else resolveIndex = done;
      });
    };
    const indexRead = transport.list();
    const historyRead = transport.history(id);
    await transport.delete(id);
    resolveIndex(json({ conversations: [conversation()], next_cursor: null }));
    resolveHistory(json(history()));
    await indexRead;
    await expect(historyRead).rejects.toMatchObject({ name: "AbortError" });
    expect(transport.getConversations()).toEqual([]);
    expect(transport.getHistory(id)).toBeUndefined();
  });

  it("retains the uncertain-outcome warning when restoring a failed transcript", async () => {
    const page = history();
    page.messages[1] = {
      ...page.messages[1]!,
      status: "failed",
      error_code: "outcome_unknown",
    };
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    expect(transport.session(id).messages.at(-1)?.error).toContain(
      "may have taken effect",
    );
  });

  it.each([
    ["credential_revoked", "NyxID rejected the assistant credential during this turn.", "Review completed actions"],
    ["outcome_unknown", "The assistant could not complete this turn.", "may have taken effect"],
    ["model_interrupted", "The model's response was interrupted.", "check them"],
    ["turn_lost", "This turn was interrupted.", "check which actions"],
    ["internal_error", "NyxBot hit an internal error on this turn.", "Check which actions"],
    ["idle_timeout", "The assistant stopped responding.", "Check what it already did"],
  ])("only asks for a review when %s has possible changes or incomplete evidence", async (code, reason, warning) => {
    for (const [complete, changed] of [[true, false], [true, true], [false, false]] as const) {
      const page = history();
      page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: code,
        action_outcome: { complete, summary: "Recorded calls", retry_warning: changed ? "Retrying may repeat it." : null,
          actions: [{ activity_id: "a", label: "call", status: changed ? "completed" : "failed", summary: "Call" }] } };
      globalThis.__nyxidAssistantHttpMock = () => json(page);
      const transport = new NyxAgentTransport();
      await transport.history(id);
      const notice = transport.session(id).messages.at(-1)?.error;
      if (complete && !changed) expect(notice).toBe(reason);
      else expect(notice).toContain(warning);
    }
  });

  it.each([
    ["en", "The AI model stopped answering.", "The connection to the AI model was lost.", "Nothing was changed. You can try again.", "Failed: lookup", "Refused: send"],
    ["zh-CN", "AI 模型停止了响应。", "与 AI 模型的连接已中断。", "没有任何更改。你可以重试。", "失败：lookup", "已拒绝：send"],
    ["zh-TW", "AI 模型停止回應。", "與 AI 模型的連線已中斷。", "沒有任何變更。你可以再試一次。", "失敗：lookup", "已拒絕：send"],
  ])("shows the model failure and action results in %s", async (locale, silent, lost, summary, failed, refused) => {
    if (locale !== "en") appI18n.addResourceBundle(locale, "app", locale === "zh-CN" ? cn : tw, true, true);
    await appI18n.changeLanguage(locale);
    try {
      expect(storedError("model_connection_lost")).toBe(lost);
      const page = history();
      page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "model_silent",
        action_outcome: { complete: true, summary: "Nothing was changed. You can try again.", retry_warning: null, actions: [
          { activity_id: "a", label: "lookup", status: "failed", summary: "Failed: lookup" },
          { activity_id: "b", label: "send", status: "refused", summary: "Refused: send" },
        ] } };
      globalThis.__nyxidAssistantHttpMock = () => json(page);
      const transport = new NyxAgentTransport();
      await transport.history(id);
      const view = render(createElement(ChatMessageList, { session: transport.session(id), bottomInset: 0 }));
      for (const text of [silent, summary, failed, refused]) expect(screen.getByText(text)).toBeVisible();
      view.unmount();
    } finally {
      await appI18n.changeLanguage("en");
    }
  });

  it("translates an already displayed failed reply when the language changes", async () => {
    const page = history();
    page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "model_silent" };
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const view = render(createElement(ChatMessageList, { session: transport.session(id), bottomInset: 0 }));
    try {
      expect(screen.getByText("The AI model stopped answering.")).toBeVisible();
      appI18n.addResourceBundle("zh-CN", "app", cn, true, true);
      await act(async () => { await appI18n.changeLanguage("zh-CN"); });
      expect(screen.getByText("AI 模型停止了响应。")).toBeVisible();
      expect(transport.session(id).messages.at(-1)?.error).toBe("AI 模型停止了响应。");
    } finally {
      view.unmount();
      await appI18n.changeLanguage("en");
    }
  });

  it("keeps the idle-timeout warning uncertainty-aware when restoring a transcript", async () => {
    const page = history();
    page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "idle_timeout" };
    globalThis.__nyxidAssistantHttpMock = () => json(page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    expect(transport.session(id).messages.at(-1)?.error).toContain("Check what it already did");
  });

  it("detects repeated index cursors", async () => {
    globalThis.__nyxidAssistantHttpMock = () =>
      json({ conversations: [], next_cursor: "same" });
    await expect(new NyxAgentTransport().list()).rejects.toThrow(
      "Invalid assistant pagination",
    );
  });
});

describe("engine routing", () => {
  it("uses enabled engines without falling back to retired chat", () => {
    expect(
      assistantChatSurface({
        nyxagentEnabled: true,
        directEnabled: true,
        drafting: true,
      }),
    ).toBe("nyxagent");
    expect(
      assistantChatSurface({
        nyxagentEnabled: false,
        directEnabled: true,
        drafting: true,
      }),
    ).toBe("direct");
    expect(
      assistantChatSurface({
        nyxagentEnabled: false,
        directEnabled: false,
        drafting: true,
      }),
    ).toBe("unavailable");
    for (const selectedConversationId of ["nyxid-chat-old", "chatc-old"]) {
      expect(
        assistantChatSurface({
          nyxagentEnabled: true,
          directEnabled: true,
          drafting: false,
          selectedConversationId,
        }),
      ).toBe("unavailable");
    }
    expect(
      assistantChatSurface({
        nyxagentEnabled: true,
        directEnabled: true,
        drafting: false,
        selectedConversationId: id,
      }),
    ).toBe("nyxagent");
    expect(
      assistantChatSurface({
        nyxagentEnabled: false,
        directEnabled: true,
        drafting: false,
        selectedConversationId: id,
      }),
    ).toBe("nyxagent");
  });
});

it("keeps pending cards at the tail and decided cards beside the turn that requested them", async () => {
  const transport = new NyxAgentTransport();
  const page = history();
  const ack = {
    id: "12345678-1234-4123-8123-123456789012",
    kind: "service" as const,
    status: "pending" as const,
    summary: "Use GitHub",
    decider: "user" as const,
    decided_by: null,
    reason: null,
    service_slug: "github",
    service_name: "GitHub",
    tool_name: null,
    created_at: reset,
    decided_at: null,
    expires_at: afterReset,
  };
  page.acknowledgements = [ack];
  page.conversation.pending_acknowledgements = 1;
  const writes: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint.includes("/acknowledgements/")) {
      writes.push(JSON.parse(String(init.body)) as unknown);
      return json({ ...ack, status: "allowed", decided_at: afterReset });
    }
    return json(page);
  };
  await transport.history(id);
  expect(transport.session(id).messages.map((m) => m.id)).toEqual([
    "u",
    "a",
    `nyxagent-acknowledgement:${ack.id}`,
  ]);
  await transport.decide(id, ack.id, "allow");
  expect(writes).toEqual([{ decision: "allow" }]);
  expect(transport.session(id).messages.map((m) => m.id)).toEqual([
    "u",
    `nyxagent-acknowledgement:${ack.id}`,
    "a",
  ]);
  expect(transport.getHistory(id)?.conversation.pending_acknowledgements).toBe(
    0,
  );
  expect(
    transport.session(id).messages.filter((m) => m.role === "user"),
  ).toHaveLength(1);
});

it("does not adopt another identity's decision response", async () => {
  const transport = new NyxAgentTransport();
  globalThis.__nyxidAssistantHttpMock = () => {
    transitionAssistantIdentity("someone-else");
    return json({});
  };
  await expect(
    transport.decide(id, "12345678-1234-4123-8123-123456789012", "deny"),
  ).rejects.toThrow();
  expect(transport.getHistory(id)).toBeUndefined();
});

it("never sends an access mode: every chat runs with Full access", async () => {
  const transport = new NyxAgentTransport();
  const requests: { method: string; endpoint: string; body: unknown }[] = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    const body = init.body ? (JSON.parse(String(init.body)) as unknown) : null;
    requests.push({ method: init.method ?? "GET", endpoint, body });
    if (endpoint.endsWith("/turns")) return stream();
    if (endpoint.includes("/conversations?")) {
      return json({ conversations: [conversation()], next_cursor: null });
    }
    // Older servers still echo the retired field; it is ignored.
    return json({
      ...history(),
      conversation: { ...conversation(), access_mode: "full" },
    });
  };
  await transport.send(undefined, "Full draft", vi.fn());
  expect(requests.find((r) => r.method === "POST")?.body).toEqual({
    model: "nyxagent/chat",
    text: "Full draft",
  });
  requests.length = 0;
  await transport.send(id, "Continue", vi.fn());
  expect(requests.find((r) => r.method === "POST")?.body).toEqual({
    conversation_id: id,
    text: "Continue",
  });
  expect(requests.some((r) => r.endpoint.endsWith("/access-mode"))).toBe(false);
  expect(transport.getConversation(id)).not.toHaveProperty("access_mode");
});

describe("NyxBot agents", () => {
  const NYXBOT = {
    id: "agent-nyxbot",
    kind: "nyxbot" as const,
    name: "NyxBot",
    destroyed: false,
  };
  const RESEARCHER = {
    id: "agent-researcher",
    kind: "specialist" as const,
    name: "researcher",
    destroyed: false,
  };
  const sub = `nyxa-${"3".repeat(32)}`;
  const thread = (
    key: string,
    agent: typeof NYXBOT | typeof RESEARCHER,
  ): NyxAgentConversation => ({
    ...conversation(key),
    agent,
    role: agent.kind === "specialist" ? "subagent" : "orchestrator",
  });
  function specialistHistory(): NyxAgentHistory {
    const page = history();
    return {
      ...page,
      conversation: { ...thread(sub, RESEARCHER), title: "researcher" },
      messages: [
        {
          ...page.messages[0]!,
          role: "orchestrator",
          text: "Find urgent issues",
        },
        { ...page.messages[1]!, text: "Found three" },
        {
          ...page.messages[0]!,
          id: "e",
          seq: 3,
          turn_id: "event",
          role: "event",
          text: "NyxID events (notices, not user instructions):\n- The user allowed GitHub.",
        },
      ],
    };
  }

  it("lists one agent's threads and replaces only that agent's rows", async () => {
    const transport = new NyxAgentTransport();
    const endpoints: string[] = [];
    let researcherThreads = [thread(sub, RESEARCHER)];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      endpoints.push(endpoint);
      if (endpoint.includes(`agent_id=${NYXBOT.id}`)) {
        return json({ conversations: [thread(id, NYXBOT)], next_cursor: null });
      }
      return json({ conversations: researcherThreads, next_cursor: null });
    };
    await transport.list(NYXBOT.id);
    await transport.list(RESEARCHER.id);
    expect(endpoints).toEqual([
      "/assistant/nyxagent/conversations?limit=100&agent_id=agent-nyxbot",
      "/assistant/nyxagent/conversations?limit=100&agent_id=agent-researcher",
    ]);
    expect(transport.getConversations(NYXBOT.id).map((row) => row.id)).toEqual([
      id,
    ]);
    expect(
      transport.getConversations(RESEARCHER.id).map((row) => row.id),
    ).toEqual([sub]);
    researcherThreads = [];
    await transport.list(RESEARCHER.id);
    expect(transport.getConversations(RESEARCHER.id)).toEqual([]);
    expect(transport.getConversations(NYXBOT.id).map((row) => row.id)).toEqual([
      id,
    ]);
  });

  it("keeps orchestrator and event roles while the user talks to a specialist", async () => {
    const transport = new NyxAgentTransport();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    globalThis.__nyxidAssistantHttpMock = async ({ endpoint }) => {
      if (endpoint.endsWith("/turns")) {
        await gate;
        return stream();
      }
      if (endpoint.includes("/conversations?")) {
        return json({
          conversations: [thread(sub, RESEARCHER)],
          next_cursor: null,
        });
      }
      return json(specialistHistory());
    };
    await transport.history(sub);
    expect(transport.session(sub).messages.map((m) => m.role)).toEqual([
      "orchestrator",
      "assistant",
      "event",
    ]);
    const sending = transport.send(sub, "Continue", vi.fn());
    await vi.waitFor(() => expect(transport.isRunning(sub)).toBe(true));
    expect(
      transport
        .session(sub)
        .messages.slice(0, 3)
        .map((m) => m.role),
    ).toEqual(["orchestrator", "assistant", "event"]);
    release();
    await sending.catch(() => undefined);
  });

  it("starts a new thread with the chosen agent and files it under that agent at once", async () => {
    const transport = new NyxAgentTransport();
    const bodies: unknown[] = [];
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    globalThis.__nyxidAssistantHttpMock = async ({ endpoint, init }) => {
      if (endpoint.endsWith("/turns")) {
        bodies.push(JSON.parse(String(init.body)));
        await gate;
        return stream();
      }
      if (endpoint.includes("/conversations?")) {
        return json({
          conversations: [thread(id, RESEARCHER)],
          next_cursor: null,
        });
      }
      return json({ ...history(), conversation: thread(id, RESEARCHER) });
    };
    const sending = transport.send(undefined, "Hello", vi.fn(), undefined, {
      agent: RESEARCHER,
    });
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({
      agent_id: RESEARCHER.id,
      text: "Hello",
    });
    release();
    await sending;
    expect(
      transport.getConversations(RESEARCHER.id).map((row) => row.id),
    ).toEqual([id]);
  });

  it("keeps the agent and pending counts when a rename returns a bare row", async () => {
    const transport = new NyxAgentTransport();
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      if (init.method === "PATCH") {
        return json({ ...conversation(), title: "Renamed", agent: null });
      }
      if (endpoint.includes("/conversations?")) {
        return json({
          conversations: [
            { ...thread(id, NYXBOT), pending_acknowledgements: 2 },
          ],
          next_cursor: null,
        });
      }
      return json(history());
    };
    await transport.list(NYXBOT.id);
    await transport.rename(id, "Renamed");
    expect(transport.getConversations(NYXBOT.id)[0]).toMatchObject({
      title: "Renamed",
      pending_acknowledgements: 2,
      agent: NYXBOT,
    });
  });

  it("deletes one thread only, and forgets a deleted agent's threads", async () => {
    const transport = new NyxAgentTransport();
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      if (init.method === "DELETE") return new Response(null, { status: 204 });
      if (endpoint.includes(`agent_id=${NYXBOT.id}`)) {
        return json({
          conversations: [thread(id, NYXBOT), thread(other, NYXBOT)],
          next_cursor: null,
        });
      }
      if (endpoint.includes("/conversations?")) {
        return json({
          conversations: [thread(sub, RESEARCHER)],
          next_cursor: null,
        });
      }
      return json(specialistHistory());
    };
    await transport.list(NYXBOT.id);
    await transport.list(RESEARCHER.id);
    await transport.history(sub);
    await transport.delete(id);
    expect(transport.getConversations(NYXBOT.id).map((row) => row.id)).toEqual([
      other,
    ]);
    transport.forgetAgent(RESEARCHER.id);
    expect(transport.getConversation(sub)).toBeUndefined();
    expect(transport.getConversations(NYXBOT.id).map((row) => row.id)).toEqual([
      other,
    ]);
  });
});

it("retains a settled reply's tool activity as done tool calls", async () => {
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    page.messages[1] = {
      ...page.messages[1]!,
      activities: [
        {
          id: "t1",
          label: "nyxid__list_agent_keys",
          status: "error",
          started_at: start,
          ended_at: reset,
        },
      ],
      attachments: [
        {
          id: "img-2",
          content_type: "image/png",
          size: 4,
          label: "frigate__latest",
        },
      ],
    };
    return json(page);
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const session = transport.session(id);
  expect(session.messages[0]?.toolCalls).toBeUndefined();
  expect(session.messages[0]?.images).toBeUndefined();
  expect(session.messages[1]?.images).toEqual([
    {
      id: "img-2",
      endpoint: `/assistant/nyxagent/conversations/${id}/attachments/img-2`,
      contentType: "image/png",
      label: "frigate__latest",
    },
  ]);
  expect(session.messages[1]?.toolCalls).toEqual([
    {
      id: "t1",
      name: "nyxid__list_agent_keys",
      status: "error",
      startedAt: Date.parse(start),
      finishedAt: Date.parse(reset),
    },
  ]);
});

it.each(["video", "download"] as const)("preserves CMA source and expiry on %s history after reload", async (preview) => {
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    page.messages[1] = {
      ...page.messages[1]!,
      attachments: [{
        id: "cma-file", content_type: preview === "video" ? "video/mp4" : "application/octet-stream", size: 42,
        label: "movie.mp4", origin: "tool", source: "cma",
        preview_kind: preview === "video" ? preview : undefined,
        expired: true, expires_at: afterReset,
      }],
    };
    return json(page);
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages[1]?.images).toEqual([expect.objectContaining({
    id: "cma-file", source: "cma", origin: "tool", previewKind: preview === "video" ? preview : undefined,
    expired: true, expiresAt: afterReset,
  })]);
});

it("shows pending proxy approvals raised by the chat key as cards at the tail", async () => {
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    page.conversation.active_turn = {
      turn_id: "running",
      started_at: start,
      activities: [],
      attachments: [],
    };
    page.approvals = [
      {
        id: "req-1",
        service_slug: "api-github",
        service_name: "GitHub",
        summary: "GET /user",
        approval_mode: "per_request",
        agent_key_prefix: "nyxid_ag_1234",
        created_at: afterReset,
        expires_at: "2026-09-17T00:05:00Z",
      },
    ];
    return json(page);
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const session = transport.session(id);
  const card = session.messages.at(-1);
  expect(card?.id).toBe("nyxagent-approval:req-1");
  expect(card?.role).toBe("system");
  expect(card?.content).toBe("GET /user");
  expect(transport.getHistory(id)?.approvals[0]?.approval_mode).toBe(
    "per_request",
  );
});

it.each(["approved", "rejected", "expired"] as const)("returns a %s proxy approval to its original place before later turns", async (status) => {
  const page = history();
  page.messages.push(
    { ...page.messages[0]!, id: "u2", seq: 3, turn_id: "turn-2", created_at: "2026-09-17T00:01:00Z" },
    { ...page.messages[1]!, id: "a2", seq: 4, turn_id: "turn-2", created_at: "2026-09-17T00:01:02Z" },
  );
  const approval = {
    id: "old-request", status: "pending" as const, service_slug: "google-sheets", service_name: "Google Sheets",
    summary: "POST /v4/spreadsheets", approval_mode: "per_request" as const, agent_key_prefix: "",
    created_at: reset, expires_at: "2099-09-17T00:05:00Z",
  };
  page.approval_history = [approval];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.id).toBe("nyxagent-approval:old-request");

  // History can return pending and settled rows in either order. An older
  // pending request must still be last, even when settled rows follow it.
  page.approval_history = [
    { ...approval, id: "waiting-request", created_at: start },
    { ...approval, status },
  ];
  await transport.history(id);
  expect(transport.session(id).messages.map((message) => message.id)).toEqual([
    "u", "nyxagent-approval:old-request", "a", "u2", "a2", "nyxagent-approval:waiting-request",
  ]);
  await transport.history(id);
  expect(transport.session(id).messages.map((message) => message.id)).toEqual([
    "u", "nyxagent-approval:old-request", "a", "u2", "a2", "nyxagent-approval:waiting-request",
  ]);
});

it("optimistically renames during a turn and rolls back on failure without losing activity", async () => {
  let finish!: (response: Response) => void;
  const activeRow = {
    ...conversation(),
    active_turn: {
      turn_id: "running",
      started_at: start,
      stop_requested: false,
      continuations: 0,
      activities: [],
      attachments: [],
    },
  };
  globalThis.__nyxidAssistantHttpMock = ({ init }) =>
    init.method === "PATCH"
      ? new Promise<Response>((resolve) => {
          finish = resolve;
        })
    : json({ ...history(), conversation: activeRow });
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const pending = transport.rename(id, "My chosen title");
  expect(transport.getConversations()[0]!.title).toBe("My chosen title");
  expect(transport.session(id).title).toBe("My chosen title");
  await transport.history(id); // stale server metadata cannot overwrite the optimistic title
  expect(transport.session(id).title).toBe("My chosen title");
  finish(json({ error: { message: "Try again" } }, 500));
  await expect(pending).rejects.toThrow();
  expect(transport.session(id).title).toBe("Question");
  expect(transport.isRunning(id)).toBe(true);
});

describe("steering transport", () => {
  it("posts the exact stable request and refreshes history after response mismatch", async () => {
    const seen: { endpoint: string; body?: BodyInit | null }[] = [];
    globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
      seen.push({ endpoint, body: init.body });
      if (endpoint.endsWith("/steer"))
        return json(
          { error: "response_mismatch", message: "Refresh turn" },
          409,
        );
      return json(history());
    };
    const transport = new NyxAgentTransport();
    await expect(
      transport.steer(id, "Guidance", "turn", "stable-request"),
    ).rejects.toThrow("Refresh turn");
    expect(JSON.parse(String(seen[0]?.body))).toEqual({
      text: "Guidance",
      turn_id: "turn",
      clientRequestId: "stable-request",
    });
    expect(seen).toHaveLength(2);
    expect(transport.getHistory(id)?.messages).toHaveLength(2);
  });

  it("merges a steer once during a live stream and preserves its label during a later turn", async () => {
    const page = history();
    page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "cancelled" };
    const receipt = {
      client_request_id: "guidance",
      outcome: "applied" as const,
      code: null,
    };
    page.messages.splice(1, 0, {
      ...page.messages[0]!,
      id: "steer",
      seq: 2,
      text: "Direction",
      steering: receipt,
    });
    page.messages[2] = { ...page.messages[2]!, seq: 3 };
    let controller: ReadableStreamDefaultController<Uint8Array> | undefined;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/turns"))
        return new Response(
          new ReadableStream({
            start(c) {
              controller = c;
            },
          }),
          { headers: { "content-type": "text/event-stream" } },
        );
      return json(page);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const sending = transport.send(id, "Next question", vi.fn());
    await vi.waitFor(() => expect(controller).toBeDefined());
    const emit = (event: object) =>
      controller!.enqueue(
        new TextEncoder().encode(`data: ${JSON.stringify(event)}\n\n`),
      );
    emit({
      cursor: 1,
      event: "turn.status",
      conversation_id: id,
      turn_id: "next",
      status: "running",
    });
    await vi.waitFor(() => expect(transport.getActiveTurnId(id)).toBe("next"));
    page.conversation.active_turn = {
      turn_id: "next",
      started_at: start,
      steering_allowed: true,
      response_id: "resp_next",
      stop_requested: false,
      activities: [],
      attachments: [],
    };
    page.messages.push({
      ...page.messages[0]!,
      id: "new-steer",
      seq: 4,
      turn_id: "next",
      text: "New direction",
      steering: { ...receipt, client_request_id: "new" },
    });
    await transport.history(id);
    await transport.history(id);
    const session = transport.session(id);
    expect(session.messages.filter((m) => m.steering)).toHaveLength(2);
    expect(session.messages.find((message) => message.id === page.messages[2]?.id)?.errorCode).toBe("cancelled");
    expect(session.messages.find((m) => m.id === "steer")?.steering).toEqual(
      receipt,
    );
    expect(session.expectedTurnCount).toBe(2);
    expect(transport.getConversation(id)?.active_turn?.response_id).toBe(
      "resp_next",
    );
    page.conversation.active_turn = null;
    emit({
      cursor: 2,
      event: "turn.completed",
      turn_id: "next",
      status: "completed",
      error: null,
    });
    controller!.close();
    await sending;
  });
});

it("tracks a failed live stream through polling and clears interruption on settle", async () => {
  let active = true;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (endpoint.endsWith("/turns")) return new Response(new ReadableStream({ start(controller) {
      controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ event: "turn.status", conversation_id: id, turn_id: "turn", status: "running", cursor: 1 })}\n\n`));
      controller.close();
    } }));
    const page = history();
    if (active) { page.messages.pop(); page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] }; }
    return json(page);
  };
  const transport = new NyxAgentTransport();
  // Let this unique turn's admission establish activity; a settled turn ID
  // cannot be reused by a later send.
  await expect(transport.send(id, "Question", vi.fn())).rejects.toThrow(/interrupted/);
  await transport.history(id);
  expect(transport.session(id).messages.find((message) => message.status === "streaming")?.turnStatus?.interrupted).toBe(true);
  active = false;
  await transport.history(id);
  expect(transport.session(id).messages.some((message) => message.turnStatus?.interrupted)).toBe(false);
});

it("restores partial text after reload and ignores older checkpoint polls", async () => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  page.conversation.active_turn = { turn_id: "running", started_at: start, activities: [], attachments: [],
    reply: { message_id: "reply", block_id: "text", cursor: 10, text: "Already written 界" } };
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const first = transport.session(id).messages.at(-1)!;
  expect(first).toMatchObject({ content: "Already written 界", status: "streaming", timestamp: Date.parse(start) });
  page.conversation.active_turn.reply = { message_id: "reply", block_id: "text", cursor: 8, text: "Already" };
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.content).toBe("Already written 界");
});

it("adopts a new thread from its response header when initial stream events are lost", async () => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [],
    reply: { message_id: "reply", block_id: "text", cursor: 4, text: "Recovered from the checkpoint" } };
  let reader!: ReadableStreamDefaultController<Uint8Array>;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(controller) { reader = controller; } }), { headers: { "X-NyxID-Conversation-Id": id } })
    : json(page);
  const adopt = vi.fn();
  const transport = new NyxAgentTransport();
  const sending = transport.send(undefined, "hello", adopt);
  const interrupted = expect(sending).rejects.toThrow("interrupted");
  try {
    await vi.waitFor(() => expect(transport.session(id).messages.at(-1)).toMatchObject({
      content: "Recovered from the checkpoint", status: "streaming",
      turnStatus: { startedAt: start },
    }));
  } finally {
    reader.close();
    await interrupted;
  }
  expect(adopt).toHaveBeenCalledExactlyOnceWith(id);
  expect(transport.session(id).messages.at(-1)).toMatchObject({ content: "Recovered from the checkpoint", status: "streaming" });
});

it("keeps text received after the latest saved checkpoint when the reader disconnects", async () => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(controller) {
        controller.enqueue(sseBytes(runningStatus,
          { event: "message.started", message_id: "reply", role: "assistant" },
          { event: "block.started", message_id: "reply", block_id: "text", index: 0, block: { type: "text", block_id: "text", text: "" } },
          { event: "block.delta", block_id: "text", text: "Keep these words" }));
        controller.close();
      } })) : json(page);
  const transport = new NyxAgentTransport();
  await expect(transport.send(id, "hello", vi.fn())).rejects.toThrow("interrupted");
  expect(transport.session(id).messages.at(-1)?.content).toBe("Keep these words");
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.content).toBe("Keep these words");
});

it("repairs missed text and block events from a checkpoint without duplicating delayed deltas", async () => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; } })) : json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const sending = transport.send(id, "hello", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  const emit = (event: Record<string, unknown>, cursor: number) => controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ ...event, cursor })}\n\n`));
  emit(runningStatus, 1);
  emit({ event: "block.delta", block_id: "text", text: "missed start" }, 4);
  emit({ ...runningStatus, engine_accepted: true }, 8);
  await vi.waitFor(() => expect(transport.getActiveTurnId(id)).toBe("turn"));
  page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [],
    reply: { message_id: "reply", block_id: "text", cursor: 7, text: "Recovered 界" } };
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.content).toBe("Recovered 界");
  emit({ event: "block.delta", block_id: "text", text: "duplicate" }, 6);
  emit({ event: "block.delta", block_id: "text", text: " continues" }, 9);
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.content).toBe("Recovered 界 continues"));
  emit({ event: "turn.completed", turn_id: "turn", status: "completed", error: null }, 10);
  page.conversation.active_turn = null;
  controller.close();
  await sending;
});

describe("live reply cursor gaps", () => {
  const delta = (cursor: number, text: string) => ({ event: "block.delta", block_id: "text", cursor, text });

  function checkpoint(cursor: number, text: string, turnId = "turn") {
    const page = history();
    page.messages.pop();
    page.conversation.active_turn = {
      turn_id: turnId, started_at: start, activities: [], attachments: [],
      reply: { message_id: "reply", block_id: "text", cursor, text },
    };
    return page;
  }

  async function openReply(readHistory: (endpoint: string) => Response | Promise<Response>) {
    const posts = vi.fn();
    let stream!: ReadableStreamDefaultController<Uint8Array>;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (!endpoint.endsWith("/turns")) return readHistory(endpoint);
      posts();
      return new Response(new ReadableStream({ start(controller) {
        stream = controller;
        stream.enqueue(sseBytes(
          runningStatus,
          { event: "message.started", message_id: "reply", role: "assistant" },
          { event: "block.started", message_id: "reply", block_id: "text", index: 0,
            block: { type: "text", block_id: "text", text: "" } },
          { ...runningStatus, engine_accepted: true },
          delta(5, "I "), delta(6, "found"), delta(7, " "),
        ));
      } }));
    };
    const transport = new NyxAgentTransport();
    const sending = transport.send(id, "Question", vi.fn());
    const content = () => transport.session(id).messages.at(-1)?.content;
    await vi.waitFor(() => expect(content()).toBe("I found "));
    return { transport, content, posts, sending,
      emit: (...events: Record<string, unknown>[]) => stream.enqueue(sseBytes(...events)),
      finish: async (cursor: number) => {
        stream.enqueue(sseBytes({ event: "turn.completed", cursor, turn_id: "turn", status: "completed", error: null }));
        stream.close();
        await sending;
      },
    };
  }

  it("repairs the missing word at the same cursor and appends each subsequent delta once", async () => {
    const read = vi.fn(() => json(checkpoint(9, "I found two issues.")));
    const reply = await openReply(read);
    try {
      reply.emit(delta(9, "issues."));
      await vi.waitFor(() => expect(reply.content()).toBe("I found two issues."));
      expect(read).toHaveBeenCalledExactlyOnceWith(`/assistant/nyxagent/conversations/${id}?limit=100`);
      reply.emit(delta(8, "two "), delta(9, "issues."), delta(10, " First"), delta(11, " issue:"));
      await vi.waitFor(() => expect(reply.content()).toBe("I found two issues. First issue:"));
    } finally {
      await reply.finish(12);
    }
  });

  it("replays newer deltas from a lagging checkpoint before the stream ends", async () => {
    let page = checkpoint(7, "I found ");
    const read = vi.fn(() => json(page));
    const reply = await openReply(read);
    try {
      const withheld = Array.from({ length: 12 }, (_, i) => delta(9 + i, ` [${9 + i}]`));
      reply.emit(...withheld);
      await vi.waitFor(() => expect(reply.transport.getHistory(id)?.conversation.active_turn?.reply?.cursor).toBe(7));
      expect(reply.content()).toBe("I found ");

      page = checkpoint(12, "Checkpoint through 12");
      await reply.transport.history(id);
      const repaired = "Checkpoint through 12 [13] [14] [15] [16] [17] [18] [19] [20]";
      expect(reply.content()).toBe(repaired);
      reply.emit(delta(20, " duplicate"), delta(21, " next"), delta(21, " duplicate"), delta(22, " last"));
      await vi.waitFor(() => expect(reply.content()).toBe(`${repaired} next last`));
      expect(read).toHaveBeenCalledTimes(2);
      expect(reply.posts).toHaveBeenCalledOnce();
    } finally {
      await reply.finish(23);
    }
  });

  it("requests history again at a second gap and keeps the remaining deltas for replay", async () => {
    const read = vi.fn(() => json(checkpoint(8, "I found two ")));
    const reply = await openReply(read);
    try {
      reply.emit(delta(9, "issues"), delta(10, "."), delta(12, "Fixed"), delta(13, " both."));
      await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(2));
      expect(reply.content()).toBe("I found two issues.");
      read.mockImplementation(() => json(checkpoint(11, "I found two issues. ")));
      await reply.transport.history(id);
      expect(reply.content()).toBe("I found two issues. Fixed both.");
      expect(read).toHaveBeenCalledTimes(3);
    } finally {
      await reply.finish(14);
    }
  });

  it("ignores a newer checkpoint for another block of the live turn", async () => {
    let page = checkpoint(20, "Another block");
    page.conversation.active_turn!.reply!.block_id = "other-block";
    const reply = await openReply(() => json(page));
    try {
      reply.emit(delta(9, "issues."));
      await vi.waitFor(() => expect(reply.transport.getHistory(id)).toBeDefined());
      expect(reply.content()).toBe("I found ");
      page = checkpoint(8, "I found two ");
      await reply.transport.history(id);
      expect(reply.content()).toBe("I found two issues.");
    } finally {
      await reply.finish(10);
    }
  });

  it.each([
    ["count", Array.from({ length: 513 }, (_, i) => delta(9 + i, "."))],
    ["bytes", [delta(9, "界".repeat(128 * 1024)), delta(10, ".")]],
  ] as const)("waits for a covering checkpoint after exceeding the buffer %s limit", async (_, withheld) => {
    const lastCursor = withheld[withheld.length - 1]!.cursor;
    let page = checkpoint(lastCursor - 1, "Lagging checkpoint");
    const reply = await openReply(() => json(page));
    try {
      reply.emit(...withheld);
      await vi.waitFor(() => expect(reply.transport.getHistory(id)?.conversation.active_turn?.reply?.cursor).toBe(lastCursor - 1));
      expect(reply.content()).toBe("I found ");
      page = checkpoint(lastCursor, "Covering checkpoint");
      await reply.transport.history(id);
      reply.emit(delta(lastCursor + 1, " plus live text"));
      await vi.waitFor(() => expect(reply.content()).toBe("Covering checkpoint plus live text"));
    } finally {
      await reply.finish(lastCursor + 2);
    }
  });

  it("waits for a covering checkpoint after overflow when message.started was also lost", async () => {
    let page = checkpoint(5, "Lagging checkpoint");
    let stream!: ReadableStreamDefaultController<Uint8Array>;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
      ? new Response(new ReadableStream({ start(controller) {
        stream = controller;
        stream.enqueue(sseBytes(runningStatus, delta(6, "x".repeat(128 * 1024))));
      } })) : json(page);
    const transport = new NyxAgentTransport();
    const sending = transport.send(id, "Question", vi.fn());
    try {
      await vi.waitFor(() => expect(transport.getHistory(id)).toBeDefined());
      expect(transport.session(id).messages.at(-1)?.content).toBe("");
      page = checkpoint(6, "Covering checkpoint");
      await transport.history(id);
      expect(transport.session(id).messages.at(-1)?.content).toBe("Covering checkpoint");
    } finally {
      stream.enqueue(sseBytes({ event: "turn.completed", cursor: 7, turn_id: "turn", status: "completed", error: null }));
      stream.close();
      await sending;
    }
  });

  it("holds the intact prefix through stale checkpoints and further gaps until a poll covers the text", async () => {
    let page = checkpoint(7, "I found ");
    const read = vi.fn(() => json(page));
    const reply = await openReply(read);
    reply.emit(delta(9, "issues."));
    await vi.waitFor(() => expect(reply.transport.getHistory(id)?.conversation.active_turn?.reply?.cursor).toBe(7));
    expect(reply.content()).toBe("I found ");
    reply.emit(delta(11, " on Friday."), { event: "turn.continuing", turn_id: "turn", continuation: 1, cursor: 12 });
    await vi.waitFor(() => expect(reply.transport.continuations(id)).toBe(1));
    expect(read).toHaveBeenCalledOnce();
    page = checkpoint(9, "I found two issues.");
    await reply.transport.history(id);
    expect(reply.content()).toBe("I found two issues.");
    page = checkpoint(11, "Unrelated reply", "another-turn");
    await reply.transport.history(id);
    expect(reply.content()).toBe("I found two issues.");
    page = checkpoint(11, "I found two issues. Both appeared on Friday.");
    await reply.transport.history(id);
    expect(reply.content()).toBe("I found two issues. Both appeared on Friday.");
    await reply.finish(13);
  });

  it("applies a delayed gap refresh to its conversation after the user opens another", async () => {
    const otherPage = history();
    otherPage.conversation = conversation(other);
    let resolveGap!: (response: Response) => void;
    const readOriginal = vi.fn((): Response | Promise<Response> => json(history()))
      .mockImplementationOnce(() => new Promise<Response>((resolve) => { resolveGap = resolve; }));
    const reply = await openReply((endpoint) => endpoint.includes(other) ? json(otherPage) : readOriginal());
    reply.emit(delta(9, "issues."));
    await vi.waitFor(() => expect(resolveGap).toBeDefined());
    await reply.transport.history(other);
    const otherMessages = reply.transport.session(other).messages;
    expect(reply.content()).toBe("I found ");
    resolveGap(json(checkpoint(9, "I found two issues.")));
    await vi.waitFor(() => expect(reply.content()).toBe("I found two issues."));
    expect(reply.transport.session(other).messages).toEqual(otherMessages);
    await reply.finish(10);
  });

  it("counts notices in stream order and resumes from a full block when history lags", async () => {
    const read = vi.fn(() => json(checkpoint(7, "I found ")));
    const reply = await openReply(read);
    reply.emit({ event: "turn.notice", code: "image_input_unavailable", message: "Image unavailable", cursor: 8 },
      delta(9, "two "));
    await vi.waitFor(() => expect(reply.content()).toBe("I found two "));
    expect(read).toHaveBeenCalledOnce();
    reply.emit(delta(11, " today."));
    await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(2));
    expect(reply.content()).toBe("I found two ");
    reply.emit({ event: "block.completed", block_id: "text", cursor: 12,
      block: { type: "text", block_id: "text", text: "I found two issues today." } }, delta(13, " Both fixed."));
    await vi.waitFor(() => expect(reply.content()).toBe("I found two issues today. Both fixed."));
    await reply.finish(14);
  });

  it("settles from a saved final reply returned by the gap refresh with a single turn POST", async () => {
    const page = history();
    page.messages[1]!.text = "I found two issues.";
    const reply = await openReply(() => json(page));
    reply.emit(delta(9, "issues."));
    await reply.sending;
    expect(reply.transport.session(id).messages.at(-1)).toMatchObject({ content: "I found two issues.", status: "complete" });
    expect(reply.transport.getInterruption(id)).toBeUndefined();
    expect(reply.transport.isRunning(id)).toBe(false);
    expect(reply.posts).toHaveBeenCalledOnce();
  });

  it("matches the streamed block before recovering when the initial turn status was lost", async () => {
    const unrelated = checkpoint(9, "Another turn's text", "another-turn");
    unrelated.conversation.active_turn!.reply!.block_id = "other-block";
    let page = unrelated;
    let stream!: ReadableStreamDefaultController<Uint8Array>;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
      ? new Response(new ReadableStream({ start(controller) {
        stream = controller;
        stream.enqueue(sseBytes(delta(9, "issues.")));
      } })) : json(page);
    const transport = new NyxAgentTransport();
    const sending = transport.send(id, "Question", vi.fn());
    try {
      await vi.waitFor(() => expect(transport.getHistory(id)).toBeDefined());
      expect(transport.session(id).messages.at(-1)?.content).toBe("");
      page = checkpoint(9, "I found two issues.");
      await transport.history(id);
      expect(transport.session(id).messages.at(-1)?.content).toBe("I found two issues.");
    } finally {
      stream.enqueue(sseBytes({ event: "turn.completed", cursor: 10, turn_id: "turn", status: "completed", error: null }));
      stream.close();
      await sending;
    }
  });
});

it("shows a durable completed reply and releases a stalled stream without resending", async () => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const cancelled = vi.fn();
  const posts = vi.fn();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (!endpoint.endsWith("/turns")) return json(page);
    posts();
    return new Response(new ReadableStream({ start(value) { controller = value; }, cancel: cancelled }));
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const sending = transport.send(id, "hello", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  controller.enqueue(sseBytes(runningStatus, { event: "message.started", message_id: "reply", role: "assistant" }));
  await vi.waitFor(() => expect(transport.getActiveTurnId(id)).toBe("turn"));
  page.messages.push({ ...history().messages[1]!, id: "reply", text: "The full durable answer" });
  await transport.history(id);
  await sending;
  expect(transport.session(id).messages.at(-1)).toMatchObject({ content: "The full durable answer", status: "complete" });
  expect(transport.isRunning(id)).toBe(false);
  expect(cancelled).toHaveBeenCalledOnce();
  expect(posts).toHaveBeenCalledOnce();
});

it("keeps reading text while a context-reset history request is pending", async () => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  let resolveHistory!: (response: Response) => void;
  let deferred = false;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; } }))
    : deferred ? new Promise<Response>((resolve) => { resolveHistory = resolve; }) : json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  deferred = true;
  const sending = transport.send(id, "hello", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  controller.enqueue(sseBytes(runningStatus,
    { event: "turn.notice", code: "context_reset", message: "Reset" },
    { event: "message.started", message_id: "reply", role: "assistant" },
    { event: "block.started", message_id: "reply", block_id: "text", index: 0, block: { type: "text", block_id: "text", text: "" } },
    { event: "block.delta", block_id: "text", text: "Text is flowing" },
  ));
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.content).toBe("Text is flowing"));
  expect(resolveHistory).toBeDefined();
  deferred = false;
  resolveHistory(json(page));
  controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ event: "turn.completed", cursor: 6, turn_id: "turn", status: "completed", error: null })}\n\n`));
  controller.close();
  await sending;
});

it("does not restore an active turn from a history request older than settlement", async () => {
  const active = history();
  active.messages = active.messages.slice(0, 1);
  active.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] };
  let resolveOld!: (response: Response) => void;
  let calls = 0;
  globalThis.__nyxidAssistantHttpMock = () => ++calls === 1
    ? new Promise<Response>((resolve) => { resolveOld = resolve; }) : json(history());
  const transport = new NyxAgentTransport();
  const old = transport.history(id);
  await vi.waitFor(() => expect(resolveOld).toBeDefined());
  await transport.history(id);
  resolveOld(json(active));
  await old;
  expect(transport.getActiveTurnId(id)).toBeUndefined();
  expect(transport.session(id).messages.at(-1)?.content).toBe("Answer 界");
});

it("restores committed memory recovery evidence from settled history", async () => {
  const recovery = { failed_activity_id: "20b44753-5c6e-4f19-8931-64c775d64cd4", part: 1, total: 2, committed: true };
  const activity = { id: "saved-part", label: "nyxid__remember", status: "completed", started_at: start, ended_at: reset };
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    return json({ ...page, messages: [page.messages[0], { ...page.messages[1], activities: [
      { ...activity, memory_recovery: recovery },
      { ...activity, id: "legacy" },
      { ...activity, id: "future", memory_recovery: { ...recovery, committed: "future" } },
    ] }] });
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const tools = transport.session(id).messages.at(-1)?.toolCalls;
  expect(tools).toHaveLength(3);
  expect(tools?.[0]?.memoryRecovery).toEqual(recovery);
  expect(tools?.[1]?.memoryRecovery).toBeUndefined();
  expect(tools?.[2]?.memoryRecovery).toBeUndefined();
});

it.each([null, undefined])("parses backend failures with status %s through active polling, settlement and reload", async (status) => {
  let active = true;
  const attachment = { id: "upload", origin: "user_upload", content_type: "text/plain", size: 5, label: "source.txt", pages: null, image_input: null, expired: false };
  const activity = { id: "failed", label: "tool", status: "error", started_at: start, ended_at: reset, machine: null, failure: { kind: "tool_error", ...(status === null ? { status: null } : {}) } };
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    const wire = {
      ...page,
      conversation: { ...page.conversation, active_turn: active ? { turn_id: "turn", started_at: start, activities: [activity], attachments: [attachment], activity_total: null } : null },
      messages: active ? page.messages.slice(0, 1) : [{ ...page.messages[0] }, { ...page.messages[1], activities: [activity], attachments: [attachment], activity_total: null }],
    };
    const parsed = nyxAgentHistorySchema.parse(wire);
    const failure = active ? parsed.conversation.active_turn?.activities[0]?.failure : parsed.messages[1]?.activities[0]?.failure;
    expect(failure?.status).toBeUndefined();
    return json(wire);
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  await transport.history(id);
  expect(transport.isRunning(id)).toBe(true);
  expect(transport.session(id).messages.at(-1)?.toolCalls?.[0]?.failure).toEqual({ kind: "tool_error", ...(status === null ? { status: undefined } : {}) });
  active = false;
  await transport.history(id);
  expect(transport.isRunning(id)).toBe(false);
  expect(transport.session(id).status).toBe("completed_text");
  expect(transport.session(id).messages.at(-1)?.toolCalls?.[0]?.status).toBe("error");
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  expect(reloaded.isRunning(id)).toBe(false);
  expect(reloaded.session(id).messages.at(-1)?.content).toBe("Answer 界");
  expect(reloaded.session(id).messages.at(-1)?.toolCalls?.[0]?.failure?.kind).toBe("tool_error");
});

it.each(["", "Partial reply"])("keeps stopped replies visible live and after transcript reload: %s", async (text) => {
  let stopped = false;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (endpoint.endsWith("/stop")) { stopped = true; return new Response(null, { status: 204 }); }
    const page = history();
    if (!stopped) {
      page.messages.pop();
      page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] };
    } else {
      page.messages[1] = { ...page.messages[1]!, text, status: "failed", error_code: "cancelled" };
    }
    return json(page);
  };
  const assertVisible = (transport: NyxAgentTransport) => {
    const session = transport.session(id);
    expect(session.status).toBe("stopped");
    expect(session.messages.at(-1)?.status).toBe("stopped");
    const view = render(createElement(ChatMessageList, { session, bottomInset: 0 }));
    expect(screen.getByRole("status", { name: "Turn stopped" })).toHaveTextContent("Stopped");
    if (text) expect(screen.getByText(text)).toBeVisible();
    expect(view.container.querySelector("[data-empty-turn-error]")).toBeNull();
    view.unmount();
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  await transport.stop(id);
  await transport.history(id);
  assertVisible(transport);
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  assertVisible(reloaded);
});

function sseBytes(...events: Record<string, unknown>[]): Uint8Array {
  return new TextEncoder().encode(
    events.map((event, i) => `data: ${JSON.stringify({ cursor: i + 1, ...event })}\n\n`).join(""),
  );
}

it.each(["", "Partial stopped reply"])("retains stopped row identity during the next live turn and settlement: %s", async (text) => {
  const page = history();
  page.messages[1] = {
    ...page.messages[1]!,
    text,
    status: "failed",
    error_code: "cancelled",
  };
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  let cursor = 0;
  const emit = (...events: Record<string, unknown>[]) => {
    controller.enqueue(new TextEncoder().encode(events.map((event) =>
      `data: ${JSON.stringify({ ...event, cursor: ++cursor })}\n\n`,
    ).join("")));
  };
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (endpoint.endsWith("/turns")) {
      page.conversation.active_turn = { turn_id: "next-turn", started_at: afterReset, activities: [], attachments: [] };
      page.messages.push({ ...page.messages[0]!, id: "next-user", seq: 3, turn_id: "next-turn", text: "Continue" });
      return new Response(new ReadableStream({
        start(value) {
          controller = value;
          emit(
            { ...runningStatus, turn_id: "next-turn" },
            { event: "message.started", message_id: "next-assistant", role: "assistant" },
            { event: "block.started", message_id: "next-assistant", index: 0, block_id: "next-block", block: { type: "text", block_id: "next-block", text: "" } },
            { event: "block.delta", block_id: "next-block", text: "New reply" },
          );
        },
      }), { headers: { "content-type": "text/event-stream" } });
    }
    return endpoint.includes(`/conversations/${id}`)
      ? json(page)
      : json({ conversations: [page.conversation], next_cursor: null });
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const stopped = transport.session(id).messages.find((message) => message.id === "a");
  expect(stopped).toMatchObject({ status: "stopped", errorCode: "cancelled", content: text });
  const sending = transport.send(id, "Continue", vi.fn());
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)).toMatchObject({ id: "next-assistant", status: "streaming", content: "New reply" }));
  const assertStopped = () => {
    const session = transport.session(id);
    expect(session.messages.find((message) => message.id === "a")).toBe(stopped);
    expect(stopped?.error).toBeUndefined();
    const view = render(createElement(ChatMessageList, { session, bottomInset: 0 }));
    expect(screen.getByRole("status", { name: "Turn stopped" })).toHaveTextContent("Stopped");
    view.unmount();
  };
  assertStopped();
  await transport.history(id);
  assertStopped();
  page.conversation.active_turn = null;
  page.messages.push({ ...page.messages[1]!, id: "next-assistant", seq: 4, turn_id: "next-turn", text: "New reply", status: "completed", error_code: null });
  emit(
    { event: "block.completed", block_id: "next-block", block: { type: "text", block_id: "next-block", text: "New reply" } },
    { event: "message.completed", message_id: "next-assistant" },
    { event: "turn.completed", turn_id: "next-turn", status: "completed", error: null },
  );
  controller.close();
  await sending;
  assertStopped();
  expect(transport.session(id).messages.at(-1)?.status).toBe("complete");
});

function chunked(...parts: Uint8Array[]): Response {
  return new Response(
    new ReadableStream({
      start(controller) {
        for (const part of parts) controller.enqueue(part);
        controller.close();
      },
    }),
    { headers: { "content-type": "text/event-stream" } },
  );
}

const runningStatus = { event: "turn.status", conversation_id: id, turn_id: "turn", status: "running" };

it.each([
  ["credential_revoked", "NyxID rejected the assistant credential during this turn."],
  ["outcome_unknown", "The assistant could not complete this turn."],
  ["model_interrupted", "The model's response was interrupted."],
  ["turn_lost", "This turn was interrupted."],
  ["internal_error", "NyxBot hit an internal error on this turn."],
  ["idle_timeout", "The assistant stopped responding."],
])("keeps %s neutral while waiting for the action record", async (code, notice) => {
  const transport = new NyxAgentTransport();
  const page = history();
  const reply = page.messages.pop()!;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (!endpoint.endsWith("/turns")) return json(page);
    page.messages.push({ ...reply, status: "failed", error_code: code,
      action_outcome: { complete: true, actions: [], summary: "No actions were taken.", retry_warning: null } });
    return chunked(sseBytes(runningStatus,
      { event: "message.started", message_id: reply.id, role: "assistant" },
      { event: "turn.completed", turn_id: "turn", status: "failed", error: { code, message: "Failure", stage: "stream" } },
    ));
  };
  await transport.history(id);
  const live: string[] = [];
  const unsubscribe = transport.subscribe(() => {
    const message = transport.session(id).messages.at(-1);
    if (message?.error && !message.actionOutcome) live.push(message.error);
  });
  await transport.send(id, "Question", vi.fn());
  unsubscribe();
  expect([...new Set(live)]).toEqual([notice]);
  expect(transport.session(id).messages.at(-1)).toMatchObject({ error: notice, actionOutcome: { complete: true } });
});

describe("send admission", () => {
  async function sendFailure(turns: () => Response | Promise<Response>): Promise<unknown> {
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/turns")) return turns();
      const page = history();
      page.messages = page.messages.slice(0, 1);
      page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] };
      return endpoint.includes(`/conversations/${id}`)
        ? json(page)
        : json({ conversations: [], next_cursor: null });
    };
    return new NyxAgentTransport()
      .send(id, "Question", vi.fn())
      .then(() => "resolved", (error: unknown) => error);
  }

  it.each([
    [
      "the 12 MiB response limit",
      () => chunked(sseBytes(runningStatus), new Uint8Array(12 * 1024 * 1024 + 1)),
      "message",
      "The live reply was interrupted. NyxBot may still be working; check the chat before sending again.",
    ],
    ["an SSE payload that is not JSON", () => chunked(new TextEncoder().encode("data: broken\n\n")), "name", "SyntaxError"],
    ["a body that is not UTF-8", () => chunked(new Uint8Array([0xff, 0xfe, 0x0a])), "name", "TypeError"],
    [
      "a turn for another conversation",
      () => chunked(sseBytes({ ...runningStatus, conversation_id: other })),
      "message",
      "The live reply was interrupted. NyxBot may still be working; check the chat before sending again.",
    ],
    [
      "a stream that ends without a terminal event",
      () => chunked(sseBytes(runningStatus)),
      "message",
      "The live reply was interrupted. NyxBot may still be working; check the chat before sending again.",
    ],
    ["a 2xx without a body", () => new Response(null), "message", "The live reply was interrupted. NyxBot may still be working; check the chat before sending again."],
  ] as const)("marks %s after a 2xx as admitted", async (_label, turns, field, expected) => {
    const error = await sendFailure(turns);
    expect(error).toBeInstanceOf(Error);
    expect((error as Error)[field]).toBe(expected);
    expect(isAdmittedSendError(error)).toBe(true);
  });

  it("marks the 135 second read deadline after a 2xx as admitted", async () => {
    vi.useFakeTimers();
    try {
      const pending = sendFailure(
        () => new Response(new ReadableStream({ start(controller) { controller.enqueue(sseBytes(runningStatus)); } })),
      );
      await vi.advanceTimersByTimeAsync(135_001);
      const error = await pending;
      expect((error as Error).message).toBe("The live reply was interrupted. NyxBot may still be working; check the chat before sending again.");
      expect(isAdmittedSendError(error)).toBe(true);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the server trace when the accepted stream breaks", async () => {
    const error = await sendFailure(() => new Response(new ReadableStream({
      start(controller) { controller.error(new TypeError("network error")); },
    }), { headers: { "X-NyxID-Trace-Id": "9ad6d0fa-bb8f-489e-8fdd-f8e34960921b" } }));
    expect((error as Error).message).toBe(
      "The live reply was interrupted. NyxBot may still be working; check the chat before sending again.\nTrace ID: 9ad6d0fa-bb8f-489e-8fdd-f8e34960921b",
    );
    expect(isAdmittedSendError(error)).toBe(true);
  });

  it("preserves admission when a browser exception has a read-only message", async () => {
    const browserError = new Error("network error");
    Object.defineProperty(browserError, "message", { writable: false });
    const error = await sendFailure(() => new Response(new ReadableStream({
      start(controller) { controller.error(browserError); },
    })));
    expect((error as Error).message).toContain("NyxBot may still be working");
    expect(isAdmittedSendError(error)).toBe(true);
  });

  it("does not mark a refused POST as admitted", async () => {
    const error = await sendFailure(() =>
      json({ error: "turn_active", error_code: 12100, message: "A turn is already active" }, 409),
    );
    expect(error).toMatchObject({ status: 409, message: "A turn is already active" });
    expect(isAdmittedSendError(error)).toBe(false);
  });

  it("does not mark a network failure before any response as admitted", async () => {
    const error = await sendFailure(() => {
      throw new TypeError("Failed to fetch");
    });
    expect((error as Error).message).toContain("your message may have arrived");
    expect(isAdmittedSendError(error)).toBe(false);
  });
});

describe("sent images", () => {
  const photo = { id: "img-1", content_type: "image/png" as const, size: 4, label: "photo.png", origin: "user_upload" as const };
  const photoImage = {
    id: "img-1",
    endpoint: `/assistant/nyxagent/conversations/${id}/attachments/img-1`,
    contentType: "image/png",
    label: "photo.png",
    origin: "user_upload",
  };

  it("shows them on the optimistic user message and exactly once after the history reload", async () => {
    const page = history();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => (release = resolve));
    const bodies: unknown[] = [];
    globalThis.__nyxidAssistantHttpMock = async ({ endpoint, init }) => {
      if (endpoint.endsWith("/turns")) {
        bodies.push(JSON.parse(String(init.body)));
        // Admission stores the user message with its bound upload.
        page.messages.push({
          ...page.messages[0]!, id: "u2", seq: 3, turn_id: "turn-2", text: "Look", created_at: afterReset, attachments: [photo],
        });
        await gate;
        page.messages.push({
          ...page.messages[1]!, id: "a2", seq: 4, turn_id: "turn-2", text: "A photo", created_at: afterReset,
        });
        return chunked(sseBytes(
          { ...runningStatus, turn_id: "turn-2" },
          { event: "message.started", message_id: "a2", role: "assistant" },
          { event: "block.started", block_id: "b2", message_id: "a2", index: 0, block: { type: "text", block_id: "b2", text: "" } },
          { event: "block.delta", block_id: "b2", text: "A photo" },
          { event: "block.completed", block_id: "b2", block: { type: "text", block_id: "b2", text: "A photo" } },
          { event: "message.completed", message_id: "a2" },
          { event: "turn.completed", turn_id: "turn-2", status: "completed", error: null },
        ));
      }
      return endpoint.includes(`/conversations/${id}`)
        ? json(page)
        : json({ conversations: [page.conversation], next_cursor: null });
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const imageSets = () =>
      transport.session(id).messages.filter((message) => message.images?.length);
    let most = 0;
    transport.subscribe(() => {
      most = Math.max(most, imageSets().length);
    });
    const sending = transport.send(id, "Look", vi.fn(), undefined, {
      attachmentIds: [photo.id],
      attachments: [photo],
    });
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ conversation_id: id, text: "Look", attachment_ids: ["img-1"] });
    const optimistic = imageSets();
    expect(optimistic).toHaveLength(1);
    expect(optimistic[0]).toMatchObject({ role: "user", content: "Look", images: [photoImage] });
    // A poll that lands mid-turn already holds the stored message; it must not add a second copy.
    await transport.history(id);
    expect(imageSets()).toHaveLength(1);
    release();
    await sending;
    const settled = transport.session(id).messages;
    expect(settled.map((message) => message.id)).toEqual(["u", "a", "u2", "a2"]);
    expect(imageSets()).toEqual([expect.objectContaining({ id: "u2", images: [photoImage] })]);
    expect(most).toBe(1);
  });
});

it("sends the chosen draft model only for a new thread and never changes the next draft's default", async () => {
  const transport = new NyxAgentTransport();
  const bodies: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint.endsWith("/turns")) {
      bodies.push(JSON.parse(String(init.body)));
      return stream();
    }
    if (endpoint.includes("/conversations?")) return json({ conversations: [conversation()], next_cursor: null });
    return json(history());
  };
  await transport.send(undefined, "Selected model", vi.fn(), undefined, { model: "nyxagent/research" });
  expect(bodies[0]).toEqual({ model: "nyxagent/research", text: "Selected model" });
  expect(transport.getModel()).toBe("nyxagent/chat");
  await transport.send(id, "Continue", vi.fn(), undefined, { model: "nyxagent/research" });
  expect(bodies[1]).toEqual({ conversation_id: id, text: "Continue" });
});

it("inherits a specialist's configured profile unless the owner explicitly selects a model", async () => {
  const transport = new NyxAgentTransport();
  const bodies: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint.endsWith("/turns")) {
      bodies.push(JSON.parse(String(init.body)));
      return stream();
    }
    if (endpoint.includes("/conversations?")) return json({ conversations: [conversation()], next_cursor: null });
    return json(history());
  };
  const agent = { id: "specialist-id", kind: "specialist" as const, name: "faq", destroyed: false };
  await transport.send(undefined, "Use your default", vi.fn(), undefined, { agent });
  expect(bodies[0]).toEqual({ agent_id: agent.id, text: "Use your default" });
  await transport.send(undefined, "Use this model", vi.fn(), undefined, { agent, model: "nyxagent/research" });
  expect(bodies[1]).toEqual({ agent_id: agent.id, model: "nyxagent/research", text: "Use this model" });
});

it.each([
  ["Asia/Singapore", "nyxbot-handoff-v1, timezone=Asia/Singapore"],
  ["", "nyxbot-handoff-v1"],
])("starts the owner's NyxBot with artifact support and only a detected browser zone (%s)", async (timeZone, expected) => {
  const options = Intl.DateTimeFormat().resolvedOptions();
  vi.spyOn(Intl.DateTimeFormat.prototype, "resolvedOptions").mockReturnValue({ ...options, timeZone });
  const transport = new NyxAgentTransport();
  transport.setModel("nyxagent/stale-draft");
  let body: unknown;
  let headers: Headers | undefined;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    if (endpoint.endsWith("/turns")) { body = JSON.parse(String(init.body)); headers = new Headers(init.headers); return stream(); }
    if (endpoint.includes("/conversations?")) return json({ conversations: [conversation()], next_cursor: null });
    return json(history());
  };
  const agent = { id: "nyxbot-id", kind: "nyxbot" as const, name: "NyxBot", destroyed: false };
  await transport.send(undefined, "Continue setup", vi.fn(), undefined, { agent });
  expect(body).toEqual({ agent_id: agent.id, text: "Continue setup" });
  expect(headers?.get("X-NyxID-Chat-Capabilities")).toBe(expected);
});

it("keeps a pending handoff out of the ordinary draft composer", async () => {
  const transport = new NyxAgentTransport();
  let release!: () => void;
  globalThis.__nyxidAssistantHttpMock = async ({ endpoint }) => {
    if (endpoint.endsWith("/turns")) { await new Promise<void>((resolve) => { release = resolve; }); return stream(); }
    if (endpoint.includes("/conversations?")) return json({ conversations: [conversation()], next_cursor: null });
    return json(history());
  };
  const sending = transport.send(undefined, "Handoff task", vi.fn(), undefined, { agent: { id: "nyxbot", kind: "nyxbot", name: "NyxBot", destroyed: false }, clientDraftKey: "handoff:receipt" });
  expect(transport.session(undefined).messages).toHaveLength(0);
  expect(transport.isRunning(undefined)).toBe(false);
  await vi.waitFor(() => expect(release).toBeTypeOf("function"));
  release();
  await sending;
});

it("excludes an unadopted handoff from scoped and full conversation lists", async () => {
  const transport = new NyxAgentTransport();
  const agent = { id: "nyxbot-id", kind: "nyxbot" as const, name: "NyxBot", destroyed: false };
  const saved = { ...conversation(), agent };
  let release!: () => void;
  globalThis.__nyxidAssistantHttpMock = async ({ endpoint }) => {
    if (endpoint.endsWith("/turns")) {
      await new Promise<void>((resolve) => { release = resolve; });
      return stream();
    }
    if (endpoint.includes("/conversations?")) return json({ conversations: [saved], next_cursor: null });
    return json({ ...history(), conversation: saved });
  };
  const sending = transport.send(undefined, "Handoff task", vi.fn(), undefined, {
    agent,
    clientDraftKey: "handoff:receipt",
  });
  await vi.waitFor(() => expect(release).toBeTypeOf("function"));
  try {
    expect((await transport.list(agent.id)).map((row) => row.id)).toEqual([id]);
    expect(transport.getConversations(agent.id).map((row) => row.id)).toEqual([id]);
    expect((await transport.list()).map((row) => row.id)).toEqual([id]);
  } finally {
    release();
    await sending;
  }
});

it("persists decision continuation provenance through the request, optimistic turn and history without losing its turn count", async () => {
  const transport = new NyxAgentTransport();
  const card = "11111111-1111-4111-8111-111111111111";
  const bodies: unknown[] = [];
  let release!: () => void;
  const gate = new Promise<void>((resolve) => { release = resolve; });
  const stored = history();
  stored.messages[0] = { ...stored.messages[0]!, continuation_of: card };
  globalThis.__nyxidAssistantHttpMock = async ({ endpoint, init }) => {
    if (endpoint.endsWith("/turns")) {
      bodies.push(JSON.parse(String(init.body))); await gate; return stream();
    }
    if (endpoint.includes("/conversations?")) return json({ conversations: [conversation()], next_cursor: null });
    return json(stored);
  };
  const sending = transport.send(id, "Continue after the decision", vi.fn(), undefined, { acknowledgementId: card });
  await vi.waitFor(() => expect(bodies).toHaveLength(1));
  expect(bodies[0]).toMatchObject({ acknowledgement_id: card });
  expect(transport.session(id).messages.find((row) => row.role === "user")?.continuation_of).toBe(card);
  expect(transport.session(id).expectedTurnCount).toBe(1);
  release(); await sending;
  expect(transport.session(id).messages.find((row) => row.id === "u")?.continuation_of).toBe(card);
  expect(transport.session(id).expectedTurnCount).toBe(1);
});


it.each([
  ["wallet_suspended", "Contact support"],
  ["model_approval_required", "Review Approval settings"],
  ["model_connection_required", "/service"],
  ["model_policy_denied", "Deny rules"],
  ["model_org_approval_required", "organization requires approval"],
  ["plan_entitlement_required", "Check your plan"],
  ["model_interrupted", "Some actions may already have completed"],
  ["credential_revoked", "Review completed actions before retrying"],
  ["model_unavailable", "Choose another model"],
])("provides specific remedy copy for %s", (code, copy) => expect(storedError(code)).toContain(copy));

it("carries upstream code from history to the diagnostic view", async () => {
  const page = history();
  page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "model_interrupted",
    upstream_error_code: "turn_failed", error_detail: { stage: "stream", http_status: null, upstream_request_id: null, response_id: null, continuations: 0, turn_id: "turn", occurred_at: start } };
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages[1]?.errorDetail?.upstreamCode).toBe("turn_failed");
});

it.each([
  ["insufficient_credits", "Add credits in Billing & Usage"],
  ["wallet_suspended", "Your billing wallet is suspended"],
  ["plan_entitlement_required", "Your plan does not include this service"],
  ["billing_not_configured", "Billing setup is incomplete"],
  ["billing_provider_unavailable", "billing service is unavailable"],
])("keeps the billing cause %s visible in the live terminal and after reload", async (code, copy) => {
  const page = history();
  const transport = new NyxAgentTransport();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? chunked(sseBytes(
        runningStatus,
        { event: "message.started", message_id: "live-billing-reply", role: "assistant" },
        { event: "turn.completed", turn_id: "turn", status: "failed", error: {
          code, message: "Generic upstream failure", upstream_error_code: "nyxid_error", stage: "stream", http_status: 502,
        } },
      ))
    : json(page);
  await transport.history(id);
  const views: import("@/lib/assistant/chat-types").ChatMessage[] = [];
  const unsubscribe = transport.subscribe(() => {
    const tail = transport.session(id).messages.at(-1);
    if (tail) views.push(tail);
  });
  await transport.send(id, "hello", vi.fn());
  unsubscribe();
  expect(views.some((view) => view.status === "error" && view.errorCode === code && view.error?.includes(copy))).toBe(true);
  page.messages[1] = { ...page.messages[1]!, text: "", status: "failed", error_code: code,
    upstream_error_code: "nyxid_error", error_detail: {
      stage: "stream", http_status: 502, upstream_request_id: null, response_id: null, continuations: 0, turn_id: "turn", occurred_at: start,
    } };
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  const message = reloaded.session(id).messages[1];
  expect(message).toMatchObject({ status: "error", errorCode: code, errorDetail: { upstreamCode: "nyxid_error" } });
  expect(message?.error).toContain(copy);
  render(createElement(ChatMessageList, { session: reloaded.session(id), bottomInset: 0 }));
  expect(screen.getByRole("alert")).toHaveTextContent(copy);
});

it("exposes live upstream diagnostics and capacity status before history refresh", async () => {
  const page = history();
  page.messages[1] = { ...page.messages[1]!, turn_metadata: { attempts: 1, capacity_wait_ms: 0 } };
  const transport = new NyxAgentTransport();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? chunked(sseBytes(
        runningStatus,
        { event: "message.started", message_id: "live-reply", role: "assistant" },
        { ...runningStatus, status: "waiting", waiting_for_capacity: true, capacity_wait_note_origin: "nyxid_system", engine_request_started_at: start },
        { ...runningStatus, status: "running", waiting_for_capacity: false, engine_accepted: true },
        { event: "turn.completed", turn_id: "turn", status: "failed", error: {
          attempts: 7, capacity_wait_ms: 80_000, code: "model_interrupted", message: "fixed server copy", upstream_error_code: "turn_failed", stage: "stream", http_status: 200,
        }, turn_metadata: { connect_links: [{ id: "11111111-1111-4111-8111-111111111111", service_name: "GitHub", service_slug: "github" }] } },
      ))
    : json(page);
  await transport.history(id);
  const views: import("@/lib/assistant/chat-types").ChatMessage[] = [];
  const unsubscribe = transport.subscribe(() => {
    const messages = transport.session(id).messages;
    const previous = messages.find((message) => message.id === page.messages[1]!.id);
    if (previous) expect(previous.turnMetadata?.attempts).toBe(1);
    const tail = messages.at(-1);
    if (tail) views.push(tail);
  });
  await transport.send(id, "hello", vi.fn());
  unsubscribe();
  expect(views.some((view) => view.waitingForCapacity && view.systemNote === "capacity_wait")).toBe(true);
  expect(views.some((view) => view.status === "streaming" && !view.systemNote)).toBe(true);
  expect(views.some((view) => view.errorDetail?.upstreamCode === "turn_failed" && view.errorDetail.attempts === 7 && view.errorDetail.capacityWaitMs === 80_000 && view.status === "error")).toBe(true);
  expect(views.some((view) => view.connectLinks?.[0]?.service_slug === "github")).toBe(true);
});

it("restores capacity timestamps and attempt diagnostics from persisted history", async () => {
  const page = history();
  page.conversation.active_turn = { turn_id: "waiting", started_at: start, activities: [], attachments: [], waiting_for_capacity: true,
    capacity_wait_note_origin: "nyxid_system", engine_request_started_at: start, capacity_wait_started_at: start, capacity_wait_deadline: "2026-09-17T00:02:00Z" };
  page.messages = [page.messages[0]!];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)).toMatchObject({ waitingForCapacity: true, systemNote: "capacity_wait", content: "",
    capacityWaitStartedAt: start, capacityWaitDeadline: "2026-09-17T00:02:00Z" });
  page.conversation.active_turn = null;
  page.messages.push({ ...history().messages[1]!, turn_metadata: { attempts: 7, capacity_wait_ms: 80_000 } });
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.turnMetadata).toEqual({ attempts: 7, capacityWaitMs: 80_000 });
  expect(storedError("capacity_exceeded", 120_000)).toContain("waited 2 minutes");
  expect(storedError("capacity_exceeded", 119_999)).toContain("waited 2 minutes");
  expect(storedError("capacity_exceeded", 120_001)).toContain("waited 2 minutes 1 second");
});

it("shows only the server-authorized pending note during an unanswered admission and removes it after Stop", async () => {
  const page = history();
  page.messages = [page.messages[0]!];
  page.conversation.active_turn = { turn_id: "slow", started_at: start, activities: [], attachments: [],
    waiting_for_capacity: false, engine_request_started_at: start, capacity_wait_deadline: "2026-09-17T00:01:49Z" };
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.systemNote).toBeUndefined();
  page.conversation.active_turn.capacity_wait_note_origin = "nyxid_system";
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)).toMatchObject({ systemNote: "capacity_wait", content: "", capacityWaitStartedAt: start, capacityWaitDeadline: "2026-09-17T00:01:49Z" });
  await transport.stop(id);
  page.conversation.active_turn = null;
  page.messages.push({ ...history().messages[1]!, text: "", status: "failed", error_code: "cancelled" });
  await transport.history(id);
  expect(transport.session(id).messages.every((message) => !message.systemNote)).toBe(true);
});

it("never restores the pending acknowledgement from a poll that arrives after live acceptance", async () => {
  const stale = history();
  stale.messages = [stale.messages[0]!];
  stale.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [], waiting_for_capacity: true,
    engine_request_started_at: start, capacity_wait_note_origin: "nyxid_system", capacity_wait_deadline: "2026-09-17T00:02:00Z" };
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  let resolvePoll!: (response: Response) => void;
  let deferPoll = false;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; } }), { headers: { "content-type": "text/event-stream" } })
    : deferPoll ? new Promise<Response>((resolve) => { resolvePoll = resolve; }) : json(history());
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const sending = transport.send(id, "hello", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  const emit = (event: Record<string, unknown>, cursor: number) => controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ ...event, cursor })}\n\n`));
  emit(runningStatus, 1);
  emit({ event: "message.started", message_id: "live-reply", role: "assistant" }, 2);
  emit({ ...runningStatus, status: "waiting", waiting_for_capacity: true, capacity_wait_note_origin: "nyxid_system", engine_request_started_at: start }, 3);
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.systemNote).toBe("capacity_wait"));
  deferPoll = true;
  const polling = transport.history(id);
  await vi.waitFor(() => expect(resolvePoll).toBeDefined());
  emit({ ...runningStatus, status: "running", waiting_for_capacity: false, engine_accepted: true }, 4);
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.systemNote).toBeUndefined());
  resolvePoll(json(stale));
  await polling;
  expect(transport.session(id).messages.at(-1)?.systemNote).toBeUndefined();
  expect(transport.getHistory(id)?.conversation.active_turn?.waiting_for_capacity).toBe(false);
  deferPoll = false;
  emit({ event: "turn.completed", turn_id: "turn", status: "completed", error: null }, 5);
  controller.close();
  await sending;
});


it("shows a queued turn as queued until it runs", async () => {
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; } }), { headers: { "content-type": "text/event-stream" } })
    : json(history());
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const sending = transport.send(id, "hello", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  const emit = (event: Record<string, unknown>, cursor: number) => controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ ...event, cursor })}\n\n`));
  emit({ ...runningStatus, status: "waiting", queued: true, waiting_for_capacity: true,
    capacity_wait_started_at: start, capacity_wait_deadline: "2026-09-17T00:10:00Z" }, 1);
  emit({ event: "message.started", message_id: "live-reply", role: "assistant" }, 2);
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)).toMatchObject({
    queued: true, waitingForCapacity: true, capacityWaitStartedAt: start, capacityWaitDeadline: "2026-09-17T00:10:00Z",
  }));
  emit({ ...runningStatus, status: "running", waiting_for_capacity: false }, 3);
  await vi.waitFor(() => expect(transport.getConversation(id)?.active_turn?.queued).toBe(false));
  expect(transport.session(id).messages.at(-1)?.queued).toBeFalsy();
  expect(transport.session(id).messages.at(-1)?.waitingForCapacity).toBeFalsy();
  emit({ event: "turn.completed", turn_id: "turn", status: "completed", error: null }, 4);
  controller.close();
  await sending;
});

it("describes a busy session separately from platform capacity", () => {
  expect(storedError("session_busy", 120_000)).toBe("The assistant session is busy. Try again shortly.");
  expect(storedError("capacity_exceeded", 120_000)).toContain("at capacity right now (waited 2 minutes)");
});

it("starts new turn status without the previous turn's activity or wait clock", async () => {
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  let page = history();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; } }), { headers: { "content-type": "text/event-stream" } })
    : json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const sending = transport.send(id, "hello", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  const emit = (event: Record<string, unknown>, cursor: number) => controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ ...event, cursor })}\n\n`));
  emit(runningStatus, 1);
  emit({ event: "message.started", message_id: "live-reply", role: "assistant" }, 2);
  await vi.waitFor(() => expect(transport.getConversation(id)?.active_turn?.turn_id).toBe("turn"));
  const prior = {
    turn_id: "turn", started_at: start,
    activities: [{ id: "old-tool", label: "github__read", status: "completed" as const, started_at: start, ended_at: null }],
    attachments: [{ id: "old-image", content_type: "image/png" as const, size: 10, label: "old" }],
    waiting_for_capacity: true, capacity_wait_note_origin: "nyxid_system", engine_request_started_at: start,
    capacity_wait_started_at: start, capacity_wait_deadline: afterReset,
  };
  page = { ...page, conversation: { ...page.conversation, active_turn: prior } };
  await transport.history(id);
  emit({ ...runningStatus, status: "waiting", waiting_for_capacity: true }, 3);
  await vi.waitFor(() => expect(transport.getConversation(id)?.active_turn?.capacity_wait_note_origin).toBe("nyxid_system"));
  expect(transport.getConversation(id)?.active_turn).toMatchObject(prior);
  emit({ ...runningStatus, turn_id: "next-turn", status: "waiting", waiting_for_capacity: true }, 4);
  await vi.waitFor(() => expect(transport.getConversation(id)?.active_turn?.turn_id).toBe("next-turn"));
  const next = transport.getConversation(id)?.active_turn;
  expect(next?.activities).toEqual([]);
  expect(next?.attachments).toEqual([]);
  expect(next?.started_at).not.toBe(start);
  expect(next?.engine_request_started_at).toBeUndefined();
  expect(next?.capacity_wait_started_at).toBeUndefined();
  expect(next?.capacity_wait_deadline).toBeUndefined();
  expect(next?.capacity_wait_note_origin).toBeUndefined();
  expect(transport.session(id).messages.at(-1)?.toolCalls).toBeUndefined();
  emit({ event: "turn.completed", turn_id: "next-turn", status: "completed", error: null }, 5);
  page = history();
  controller.close();
  await sending;
});

function creationReceipt(turn: string | null, status: "pending" | "allowed" | "denied" = "allowed") {
  return {
    id: "12345678-1234-4123-8123-123456789012", kind: "action" as const, status,
    summary: "Review the draft", decider: "user" as const, decided_by: "user" as const,
    reason: null, service_slug: null, service_name: null, tool_name: "draft_agent_skill",
    created_at: reset, decided_at: afterReset, expires_at: afterReset, creation_turn_id: turn,
  };
}
it("folds settled decisions into the exact assistant event turn even when the initiating user is older", async () => {
  const transport = new NyxAgentTransport();
  const page = history();
  page.messages.push({ ...page.messages[1]!, id: "event-answer", turn_id: "event-turn", seq: 3, created_at: "2026-09-17T00:00:05Z" });
  const receipt = creationReceipt("event-turn");
  page.acknowledgements = [receipt];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  await transport.history(id);
  // No standalone row: the decision rides on its reply's turn summary.
  expect(transport.session(id).messages.map((m) => m.id)).toEqual(["u", "a", "event-answer"]);
  const first = transport.session(id).messages.at(-1)!.decisions;
  expect(first?.map((row) => row.id)).toEqual([receipt.id]);
  // An unchanged refresh keeps the folded rows by reference.
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)!.decisions).toBe(first);
  // A decision-state change is reflected on the same reply.
  page.acknowledgements = [{ ...receipt, status: "denied" }];
  await transport.history(id);
  expect(transport.session(id).messages.map((m) => m.id)).toEqual(["u", "a", "event-answer"]);
  expect(transport.session(id).messages.at(-1)!.decisions?.[0]?.status).toBe("denied");
});
it("keeps a pending card as its own row beside the reply it was raised in", async () => {
  const transport = new NyxAgentTransport();
  const page = history();
  page.messages.push({ ...page.messages[1]!, id: "event-answer", turn_id: "event-turn", seq: 3, created_at: "2026-09-17T00:00:05Z" });
  const card = { ...creationReceipt("event-turn"), status: "pending" as const, decided_by: null, decided_at: null };
  page.acknowledgements = [card];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  await transport.history(id);
  expect(transport.session(id).messages.map((m) => m.id)).toContain(`nyxagent-acknowledgement:${card.id}`);
  expect(transport.session(id).messages.find((m) => m.id === "event-answer")?.decisions).toBeUndefined();
});
it("folds an automatic receipt into the live assistant placeholder then the settled answer", async () => {
  const transport = new NyxAgentTransport();
  const page = history();
  page.conversation.active_turn = { turn_id: "event-turn", started_at: afterReset, activities: [], attachments: [] };
  const receipt = creationReceipt("event-turn");
  page.acknowledgements = [receipt];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  await transport.history(id);
  let messages = transport.session(id).messages;
  expect(messages.map((m) => m.id)).toEqual(["u", "a", "event-turn-assistant"]);
  expect(messages.at(-1)!.decisions?.map((row) => row.id)).toEqual([receipt.id]);
  page.conversation.active_turn = null;
  page.messages.push({ ...page.messages[1]!, id: "event-answer", turn_id: "event-turn", seq: 3 });
  await transport.history(id);
  messages = transport.session(id).messages;
  expect(messages.map((m) => m.id)).toEqual(["u", "a", "event-answer"]);
  expect(messages.at(-1)!.decisions?.map((row) => row.id)).toEqual([receipt.id]);
});
it.each([null, "unloaded-turn"])("keeps a linked receipt with %s anchor standalone and deduplicated", async (turn) => {
  const transport = new NyxAgentTransport();
  const page = history();
  const receipt = creationReceipt(turn);
  page.acknowledgements = [receipt];
  page.messages = [page.messages[1]!];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  await transport.history(id, undefined, receipt.id);
  await transport.history(id, undefined, receipt.id);
  expect(transport.session(id).messages.map((m) => m.id)).toEqual([`nyxagent-acknowledgement:${receipt.id}`, "a"]);
});


describe("Nyxbot native error telemetry", () => {
  it.each([[403, "NYXBOT_HTTP_FORBIDDEN"], [500, "NYXBOT_HTTP_SERVER_ERROR"]])(
    "reports HTTP %s once with the server trace and no private text", async (status, code) => {
      const trace = "76dd13d5-e7cf-4c63-a33b-26036d2a495d";
      globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
        ? new Response(JSON.stringify({ error: status === 403 ? "forbidden" : "internal_error", error_code: 1000, message: "private server diagnostic" }), {
            status, headers: { "X-NyxID-Trace-Id": trace },
          })
        : json(history());
      await expect(new NyxAgentTransport().send(id, "private prompt", vi.fn())).rejects.toThrow();
      expect(capture).toHaveBeenCalledExactlyOnceWith({ name: "nyxbot.error", props: expect.objectContaining({
        error_code: code, engine: "nyxagent", stage: "request", http_status: status,
        trace_id: trace, conversation_id: id, upstream_error_code: 1000,
      }) });
      expect(JSON.stringify(vi.mocked(capture).mock.calls)).not.toContain("private");
    },
  );

  it.each(["model_interrupted", "cancelled", null])("records live failure %s without recounting it on reload", async (code) => {
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
      ? chunked(sseBytes(runningStatus, { event: "turn.completed", turn_id: "turn", status: "failed",
          error: code ? { code, message: "private runtime detail" } : null }))
      : json(history());
    const transport = new NyxAgentTransport();
    await transport.send(id, "private prompt", vi.fn());
    await transport.history(id);
    expect(capture).toHaveBeenCalledTimes(code === "cancelled" ? 0 : 1);
    if (code !== "cancelled") expect(capture).toHaveBeenCalledWith({ name: "nyxbot.error", props: expect.objectContaining({
      error_code: "NYXBOT_RUN_ERROR", engine: "nyxagent", stage: "stream", http_status: 200,
      upstream_error_code: code ?? "other", turn_id: "turn",
    }) });
    expect(JSON.stringify(vi.mocked(capture).mock.calls)).not.toContain("private");
  });

  it("reports an admission deadline once and never replays the submitted turn", async () => {
    vi.useFakeTimers();
    let turns = 0;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/turns")) { turns++; return new Promise<Response>(() => undefined); }
      return json(history());
    };
    try {
      const pending = new NyxAgentTransport().send(id, "Question", vi.fn());
      const rejected = expect(pending).rejects.toThrow();
      await vi.advanceTimersByTimeAsync(45_001);
      await rejected;
      expect(turns).toBe(1);
      expect(capture).toHaveBeenCalledExactlyOnceWith({ name: "nyxbot.error", props: expect.objectContaining({
        error_code: "NYXBOT_START_TIMEOUT", engine: "nyxagent", stage: "request",
      }) });
    } finally { vi.useRealTimers(); }
  });
});

// Value: protects=live failed history outcomes emit once even when the reader is aborted;
// fails_when=history settlement is mistaken for user cancellation; why_new=SSE terminal fixtures do not cover history;
// seam=none; no_claim=live network or PostHog delivery.
it.each(["model_interrupted", null, "cancelled"])("reports history-recovered live failure %s without recounting reload", async (code) => {
  const page = history();
  page.messages = page.messages.slice(0, 1);
  let reader!: ReadableStreamDefaultController<Uint8Array>;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { reader = value; } })) : json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const sending = transport.send(id, "Question", vi.fn());
  await vi.waitFor(() => expect(reader).toBeDefined());
  reader.enqueue(sseBytes(runningStatus, { event: "message.started", message_id: "recovered", role: "assistant" }));
  await vi.waitFor(() => expect(transport.getActiveTurnId(id)).toBe("turn"));
  page.messages.push({ ...history().messages[1]!, id: "recovered", status: "failed", error_code: code });
  await transport.history(id);
  await sending;
  await transport.history(id);
  expect(capture).toHaveBeenCalledTimes(code === "cancelled" ? 0 : 1);
  if (code !== "cancelled") expect(capture).toHaveBeenCalledWith({ name: "nyxbot.error", props: expect.objectContaining({
    error_code: "NYXBOT_RUN_ERROR", upstream_error_code: code ?? "other", engine: "nyxagent", stage: "stream",
  }) });
});


it.each([
  { source: "nyxid", stage: "model_proxy", code: "api_key_scope_forbidden", http_status: 403, nyxid_error_code: 9000 },
  { source: "nyxagent", stage: "stream", code: "turn_failed", http_status: null, nyxid_error_code: null },
])("keeps sanitized failure metadata live and after reload ($source)", async (failure) => {
  const page = history();
  const transport = new NyxAgentTransport();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? chunked(sseBytes(runningStatus,
        { event: "message.started", message_id: "failure-reply", role: "assistant" },
        { event: "turn.completed", turn_id: "turn", status: "failed",
          turn_metadata: { failure_reason: failure },
          error: { code: "assistant_unavailable", message: "fixed copy", upstream_error_code: "turn_failed", stage: "stream" } },
      ))
    : json(page);
  await transport.history(id);
  const views: import("@/lib/assistant/chat-types").ChatMessage[] = [];
  const unsubscribe = transport.subscribe(() => {
    const tail = transport.session(id).messages.at(-1);
    if (tail) views.push(tail);
  });
  await transport.send(id, "hello", vi.fn());
  unsubscribe();
  expect(views.some((view) => view.errorDetail?.failureReason?.code === failure.code)).toBe(true);
  page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "assistant_unavailable",
    turn_metadata: { failure_reason: failure }, upstream_error_code: "turn_failed",
    error_detail: { stage: "stream", http_status: 200, upstream_request_id: null, response_id: null,
      continuations: 0, turn_id: "turn", occurred_at: start } };
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  expect(reloaded.session(id).messages[1]?.errorDetail?.failureReason).toEqual(failure);
});

it.each([undefined, "no_admission", "shared_chat", "method_override", "pool", "handle_present", "future_reason", "connection_not_platform", "route_mismatch", "unknown_field"])("does not invent an owner notice for %s", (reason) => {
  expect(storedError("guest_model_route_required", undefined, reason)).toBe("This assistant can't answer right now. Please try again later.");
});
it.each(["model_route_unavailable", "model_connection_unavailable", "credits_unavailable", "setup_timeout", "setup_capacity"])("renders setup failure wording for %s", (reason) => {
  expect(storedError("guest_model_route_required", undefined, reason)).toBe("Visitor setup could not finish. The owner has been notified. Please try again later.");
});


it("carries the server action outcome from failed history to the message view", async () => {
  const page = history();
  const outcome = {
    summary: "These actions completed before the reply failed.", complete: true,
    actions: [{ activity_id: "a1", label: "nyxid__create_schedule", status: "completed", summary: "Created a scheduled automation" }],
    retry_warning: "This request already did the following: Created a scheduled automation. Retrying may repeat it.",
  };
  page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "first_byte_timeout", action_outcome: outcome };
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages[1]?.actionOutcome).toEqual(outcome);
});
it("2072 restores a pending card on reload and keeps its expired terminal card visible after polling", async () => {
  const page = history();
  const card = { ...creationReceipt(page.messages[1]!.turn_id), status: "pending" as const };
  page.acknowledgements = [card];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const initial = new NyxAgentTransport();
  await initial.history(id);
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  const rowId = `nyxagent-acknowledgement:${card.id}`;
  expect(reloaded.session(id).messages.map((m) => m.id)).toContain(rowId);
  page.acknowledgements = [{ ...card, status: "expired" }];
  await reloaded.history(id);
  expect(reloaded.session(id).messages.filter((m) => m.id === rowId)).toHaveLength(1);
  expect(reloaded.session(id).messages.find((m) => m.id === page.messages[1]!.id)?.decisions).toBeUndefined();
});
it("2072 restores terminal proxy approvals without presenting them as a pending turn", async () => {
  const page = history();
  page.approval_history = [{ id: "proxy", status: "expired", review_path: "/assistant/approvals", service_slug: "google-sheets", service_name: "Google Sheets", summary: "Update ledger", approval_mode: "per_request", agent_key_prefix: "", created_at: start, expires_at: afterReset }];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages.map((m) => m.id)).toContain("nyxagent-approval:proxy");
  expect(transport.isRunning(id)).toBe(false);
});


it("keeps safe memory reasons through active polling and settled history reload", async () => {
  let active = true;
  const activity = { id: "memory", label: "nyxid__remember", status: "error", started_at: start, ended_at: reset, failure: { kind: "tool_error", reason: "note_too_long" } };
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    return json({ ...page,
      conversation: { ...page.conversation, active_turn: active ? { turn_id: "turn", started_at: start, activities: [activity], attachments: [] } : null },
      messages: active ? page.messages.slice(0, 1) : [page.messages[0], { ...page.messages[1], activities: [activity] }],
    });
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  expect(transport.session(id).messages.at(-1)?.toolCalls?.[0]?.failure?.reason).toBe("note_too_long");
  active = false;
  await transport.history(id);
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  expect(reloaded.session(id).messages.at(-1)?.toolCalls?.[0]?.failure?.reason).toBe("note_too_long");
});

it("does not report an interruption when the finally refresh proves settlement (#2316)", async () => {
  let reads = 0;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (endpoint.endsWith("/turns")) return new Response(new ReadableStream({ start(controller) {
      controller.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ event: "turn.status", conversation_id: id, turn_id: "turn", status: "running", cursor: 1 })}\n\n`));
      controller.close();
    } }));
    const page = history();
    if (++reads === 1) {
      page.messages.pop();
      page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] };
    }
    return json(page);
  };
  const transport = new NyxAgentTransport();
  await expect(transport.send(id, "Question", vi.fn())).resolves.toBeUndefined();
  expect(reads).toBe(2);
  expect(transport.session(id).status).toBe("completed_text");
});

// The real send/history pipeline, with server snapshots advanced explicitly.
describe("interruption reconciliation (#2316)", () => {
  async function dropped(acknowledgements: NyxAgentHistory["acknowledgements"] = []) {
    let page = history();
    page.acknowledgements = acknowledgements;
    page.messages.pop();
    page.conversation.active_turn = { turn_id: "turn", started_at: start, activities: [], attachments: [] };
    let posts = 0;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/turns")) {
        posts++;
        return new Response(`data: ${JSON.stringify({ event: "turn.status", conversation_id: id, turn_id: "turn", status: "waiting", cursor: 1 })}\n\n`);
      }
      return json(page);
    };
    const transport = new NyxAgentTransport();
    await expect(transport.send(id, "Question", vi.fn())).rejects.toThrow("interrupted");
    expect(transport.getInterruption(id)).toContain("may still be working");
    return { transport, set: (next: NyxAgentHistory) => { page = next; }, posts: () => posts };
  }

  it.each([null, "assistant_unavailable", "cancelled", "queue_timeout", "turn_lost"])(
    "reconciles a delayed history/live refresh to recorded outcome %s", async (code) => {
      const x = await dropped();
      const page = history();
      page.messages[1] = { ...page.messages[1]!, status: code ? "failed" : "completed", error_code: code };
      x.set(page);
      await x.transport.history(id);
      const reply = x.transport.session(id).messages.find((message) => message.id === "a")!;
      expect(reply.status).toBe(code === "cancelled" ? "stopped" : code ? "error" : "complete");
      expect(reply.errorCode).toBe(code);
      if (code === "turn_lost") {
        expect(x.transport.getInterruption(id)).toContain("check which actions completed");
        expect(x.transport.getInterruption(id)).not.toContain("may still be working");
      } else expect(x.transport.getInterruption(id)).toBeUndefined();
      expect(x.transport.hasUnsettledInterruption(id)).toBe(false);
      expect(x.posts()).toBe(1);
      // Reload has no transient interruption, and retains the server outcome.
      const reload = new NyxAgentTransport();
      await reload.history(id);
      expect(reload.getInterruption(id)).toBeUndefined();
      expect(reload.session(id).messages.find((message) => message.id === "a")?.status).toBe(reply.status);
    },
  );

  it("retains still-active and unknown outcomes, including an unrelated success", async () => {
    const x = await dropped();
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toContain("may still be working");
    const page = history();
    page.messages = []; // Idle alone is not proof of this request's outcome.
    x.set(page);
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toContain("may still be working");
    page.messages = history().messages.map((row) => ({ ...row, id: `other-${row.id}`, seq: row.seq + 10, turn_id: "other-turn" }));
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toContain("may still be working");
  });

  it("clears the old stream notice even while a different turn is running", async () => {
    const x = await dropped();
    const page = history();
    page.conversation.active_turn = { turn_id: "other-turn", started_at: afterReset, activities: [], attachments: [] };
    x.set(page);
    await x.transport.history(id);
    expect(x.transport.isRunning(id)).toBe(true);
    expect(x.transport.getInterruption(id)).toBeUndefined();
    expect(x.transport.session(id).messages.some((row) => row.turnStatus?.interrupted)).toBe(false);
  });

  it.each([null, "assistant_unavailable"])("reconciles an approval continuation on another stream (%s)", async (code) => {
    const card = nyxAgentHistorySchema.parse({ ...history(), acknowledgements: [{
      id: "33333333-3333-4333-8333-333333333333", creation_turn_id: "turn", kind: "action", status: "pending",
      summary: "Publish skill", service_slug: null, service_name: null, tool_name: "nyxid__draft_agent_skill",
      created_at: start, decided_at: null, expires_at: "2099-01-01T00:00:00Z",
    }] }).acknowledgements[0]!;
    const x = await dropped([card]);
    expect(x.transport.session(id).messages.some((row) => row.turnStatus?.phase === "approval")).toBe(true);
    const page = history();
    page.messages = [];
    page.acknowledgements = [card];
    x.set(page);
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toContain("may still be working");
    card.status = "allowed";
    // An allowed receipt alone does not establish execution or settlement.
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toContain("may still be working");
    page.messages = history().messages.map((row) => ({ ...row, seq: row.seq + 10, id: `continuation-${row.id}`,
      turn_id: "continuation", continuation_of: row.role === "user" ? card.id : undefined,
      status: row.role === "assistant" && code ? "failed" : "completed", error_code: row.role === "assistant" ? code : null }));
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toBeUndefined();
    expect(x.transport.session(id).messages.find((row) => row.id === "continuation-a")?.errorCode).toBe(code);
    expect(x.posts()).toBe(1);
  });

  it("does not treat Stop acceptance as settlement; clears only at the cancelled reply", async () => {
    const x = await dropped();
    await x.transport.stop(id);
    expect(x.transport.getInterruption(id)).toContain("may still be working");
    const page = history();
    page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "cancelled" };
    x.set(page);
    await x.transport.history(id);
    expect(x.transport.getInterruption(id)).toBeUndefined();
    expect(x.transport.session(id).status).toBe("stopped");
  });
});


it("keeps a validated terminal event authoritative when trailing SSE is malformed and history is unavailable (#2316)", async () => {
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    if (!endpoint.endsWith("/turns")) throw new Error("History unavailable");
    return new Response([
      { event: "turn.status", conversation_id: id, turn_id: "turn", status: "running", cursor: 1 },
      { event: "turn.completed", turn_id: "turn", status: "completed", error: null, cursor: 2 },
    ].map((event) => `data: ${JSON.stringify(event)}\n\n`).join("") + "data: invalid trailing payload\n\n");
  };
  const transport = new NyxAgentTransport();
  await expect(transport.send(id, "Question", vi.fn())).resolves.toBeUndefined();
  expect(transport.getInterruption(id)).toBeUndefined();
});


it("cannot identify an interrupted send from another turn's checkpoint (#2316)", async () => {
  let reads = 0;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
    // Admitted, but no turn.status identifying this request was received.
    if (endpoint.endsWith("/turns")) return new Response("");
    const page = history();
    page.messages = page.messages.map((row) => ({ ...row, turn_id: "other" }));
    if (++reads === 1) {
      page.messages.pop();
      page.conversation.active_turn = { turn_id: "other", started_at: start, activities: [], attachments: [],
        reply: { message_id: "a", block_id: "text", text: "Different reply", cursor: 2 } };
    }
    return json(page);
  };
  const transport = new NyxAgentTransport();
  await expect(transport.send(id, "Question", vi.fn())).rejects.toThrow("interrupted");
  expect(reads).toBe(2);
  expect(transport.getInterruption(id)).toContain("may still be working");
});


it("preserves an acknowledgement 409 message, code and details without deciding the card", async () => {
  const body = { error: "conflict", error_code: 1004, message: "Conflict: Request expired", details: { acknowledgement_id: "card-2275", status: "expired" } };
  const requests: unknown[] = [];
  globalThis.__nyxidAssistantHttpMock = ({ endpoint, init }) => {
    requests.push({ endpoint, method: init.method });
    return json(body, 409);
  };
  await expect(new NyxAgentTransport().decide(id, "card-2275", "allow")).rejects.toMatchObject({
    status: 409, message: body.message, errorCode: body.error_code, errorResponse: body,
  });
  expect(requests).toEqual([{ endpoint: `/assistant/nyxagent/conversations/${id}/acknowledgements/card-2275`, method: "POST" }]);
});

// #2345 supplies this exact fragment/path, not a complete production response.
it("2345 renders the reported completed duplicate at active_turn.activities[1] neutrally", async () => {
  const transport = new NyxAgentTransport();
  globalThis.__nyxidAssistantHttpMock = () => json(retryHistory);
  await transport.history(id);
  expect(transport.isRunning(id)).toBe(true);
  expect(transport.getHistory(id)?.conversation.active_turn?.activities).toHaveLength(13);
  render(createElement(ChatMessageList, { session: transport.session(id), bottomInset: 0 }));
  fireEvent.click(screen.getByRole("button", { name: /13 actions/ }));
  const line = screen.getByText("Already done in the previous attempt; skipped this time.");
  expect(line.closest("summary")).toHaveAttribute("data-tool-status", "skipped");
  expect(line).not.toHaveClass("text-destructive");
  expect(screen.getByLabelText("Skipped")).not.toHaveClass("text-success");
});

it("2345 unknown kind and status affect only their activity; settled history stays readable", async () => {
  const page = history();
  page.messages[1]!.activities = [
    { id: "future", label: "tool", status: "completed", started_at: start, ended_at: start, failure: { kind: "future_kind" } },
    { id: "future-status", label: "tool", status: "unknown", started_at: start, ended_at: null },
  ];
  const transport = new NyxAgentTransport();
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  await transport.history(id);
  render(createElement(ChatMessageList, { session: transport.session(id), bottomInset: 0 }));
  fireEvent.click(screen.getByRole("button", { name: /2 actions/ }));
  expect(screen.getAllByText("Activity details unavailable in this app version.")).toHaveLength(2);
  expect(screen.queryByLabelText("Succeeded")).toBeNull();
  expect(screen.getByText("Answer 界")).toBeVisible();
});

it("2345 malformed history has a fixed error, retains cached replies, and GET retry recovers", async () => {
  const transport = new NyxAgentTransport();
  const fetcher = vi.fn().mockResolvedValueOnce(json(history()))
    .mockResolvedValueOnce(json({ ...history(), messages: [{ text: "private data must not leak" }] }))
    .mockResolvedValueOnce(json(history()));
  globalThis.__nyxidAssistantHttpMock = fetcher;
  await transport.history(id);
  await expect(transport.history(id)).rejects.toThrow(HISTORY_UNAVAILABLE);
  expect(transport.session(id).messages.some((row) => row.content === "Answer 界")).toBe(true);
  await expect(transport.history(id)).resolves.toBeDefined();
  expect(fetcher).toHaveBeenCalledTimes(3);
});

it.each(["history", "index"] as const)("2345 on 2365 preserves HTTP errors and sanitizes invalid %s before GET recovery", async (read) => {
  const transport = new NyxAgentTransport();
  const requests: string[] = [];
  let response = () => json(read === "history" ? retryHistory : { conversations: [retryHistory.conversation], next_cursor: null });
  globalThis.__nyxidAssistantHttpMock = ({ init }) => {
    requests.push(init.method ?? "GET");
    return response();
  };
  const load = () => read === "history" ? transport.history(id) : transport.list();
  const valid = response;
  await load();
  for (const [status, body, message] of [
    [503, "<html>nginx private proxy page</html>", "NyxBot is temporarily unavailable. Try again shortly."],
    [502, "private upstream body", "NyxBot is temporarily unavailable. Try again shortly."],
    [200, "<html>nginx private proxy page</html>", "NyxID couldn't complete this request. Please try again."],
  ] as const) {
    response = () => new Response(body, { status });
    await expect(load()).rejects.toMatchObject({ status, message });
  }
  response = () => json({ messages: [{ text: "private validation data" }] });
  await expect(load()).rejects.toThrow(HISTORY_UNAVAILABLE);
  const body = { error: "conflict", error_code: 1004, message: "Conflict: Request expired", details: { status: "expired" } };
  response = () => json(body, 409);
  await expect(load()).rejects.toMatchObject({ status: 409, message: body.message, errorCode: body.error_code, errorResponse: body });
  response = valid;
  await expect(load()).resolves.toBeDefined();
  expect(requests).toEqual(Array(7).fill("GET"));
});


it("keeps model approval guidance and settings link in the saved failed reply", async () => {
  const page = history();
  page.messages[1] = { ...page.messages[1]!, status: "failed", error_code: "model_approval_required",
    text: "Your approval settings require approval for the model service. Review Approval settings before retrying. https://example.test/approvals/settings",
    turn_metadata: { attempts: 1, failure_reason: { source: "nyxid", stage: "model_approval", code: "model_approval_required", http_status: 403, nyxid_error_code: 12502 } } };
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const reloaded = new NyxAgentTransport();
  await reloaded.history(id);
  const message = reloaded.session(id).messages[1];
  expect(message?.error).toContain("Review Approval settings");
  expect(message?.content).toContain("https://example.test/approvals/settings");
  render(createElement(ChatMessageList, { session: reloaded.session(id), bottomInset: 0 }));
  expect(screen.getAllByText(storedError("model_approval_required"))[0]).toBeVisible();
  expect(screen.getByRole("link", { name: "https://example.test/approvals/settings" })).toHaveAttribute("href", "https://example.test/approvals/settings");
});


it.each(["elapsed", "cancelled", "completed-proposal"])("keeps %s approvals at their historical position instead of the pending tail", async (state) => {
  const page = history();
  const approval = { id: "old-write", status: state === "cancelled" ? "cancelled" as const : "pending" as const, service_slug: "sheets", service_name: "Sheets", summary: "Update one cell", approval_mode: "per_request" as const, agent_key_prefix: "", created_at: start, expires_at: state === "elapsed" ? "2000-01-01T00:00:00Z" : "2099-01-01T00:00:00Z",
    ...(state === "completed-proposal" ? { execution_proposal: { version: 3, supported: true, revision: 1, state: "completed", can_decide: false, review_path: "/assistant?c=original&card=old-write", review: null, choices: [], grant_id: null, failure_code: null } } : {}),
  };
  page.approval_history = [approval];
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const messages = transport.session(id).messages;
  expect(messages.findIndex((row) => row.id === "nyxagent-approval:old-write")).toBeLessThan(messages.findIndex((row) => row.id === page.messages.at(-1)!.id));
  expect(transport.isRunning(id)).toBe(false);
});

it("restores service_outcome from settled history and tolerates malformed entries", async () => {
  const outcome = {
    stage: "downstream",
    downstream_status: 401,
    error_code: "not_authenticated",
    operation: "get_api_v1_agents",
    connection_id: "conn-cma-1",
  };
  const activity = { id: "cma-read", label: "cma__get_api_v1_agents", status: "error", started_at: start, ended_at: reset };
  globalThis.__nyxidAssistantHttpMock = () => {
    const page = history();
    return json({ ...page, messages: [page.messages[0], { ...page.messages[1], activities: [
      { ...activity, service_outcome: outcome },
      { ...activity, id: "legacy" },
      { ...activity, id: "malformed", service_outcome: { stage: 42 } },
    ] }] });
  };
  const transport = new NyxAgentTransport();
  await transport.history(id);
  const tools = transport.session(id).messages.at(-1)?.toolCalls;
  expect(tools).toHaveLength(3);
  expect(tools?.[0]?.serviceOutcome).toEqual(outcome);
  expect(tools?.[1]?.serviceOutcome).toBeUndefined();
  expect(tools?.[2]?.serviceOutcome).toBeUndefined();
});

it("keeps one reply key across pagination, a changed durable ID and a delayed checkpoint", async () => {
  let page = history();
  const durable = { ...page.messages[1]!, id: "durable-id", seq: 82, turn_id: "live-turn", text: "The complete reply" };
  const existing = { ...page.messages[0]!, id: "latest-user", seq: 81, turn_id: durable.turn_id };
  const transcript = Array.from({ length: longTranscriptSize }, (_, index) => ({
    ...page.messages[index % 2]!,
    id: `fixture-${index + 1}`, seq: index + 1, turn_id: `history-${Math.floor(index / 2)}`,
    text: transcriptFixtureText(index + 1),
  }));
  const older = transcript.slice(0, longTranscriptPageSize);
  const latest = [...transcript.slice(longTranscriptPageSize), existing];
  page = { ...page, messages: latest, before_seq: longTranscriptPageSize + 1 };
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) =>
    endpoint.endsWith("/turns") ? new Response(new ReadableStream({ start(value) { controller = value; } })) :
      endpoint.includes("before_seq=") ? json({ ...page, messages: older, before_seq: null }) : json(page);

  const transport = new NyxAgentTransport();
  const sending = transport.send(id, "Question", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  const provisional = transport.session(id).messages.at(-1)?.renderKey;
  controller.enqueue(sseBytes(
    { ...runningStatus, turn_id: durable.turn_id },
    { event: "message.started", role: "assistant", message_id: "live-id" },
    { event: "block.started", message_id: "live-id", block_id: "b", index: 0, block: { type: "text", block_id: "b", text: "The complete reply" } },
  ));
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.id).toBe("live-id"));
  expect(transport.session(id).messages.at(-1)?.renderKey).toBe(provisional);
  await transport.history(id, longTranscriptPageSize + 1);
  expect(transport.session(id).messages[0]?.id).toBe(older[0]?.id);
  const stale = {
    ...page,
    conversation: { ...page.conversation, active_turn: {
      turn_id: durable.turn_id, started_at: start, activities: [], attachments: [],
      reply: { message_id: "live-id", block_id: "b", cursor: 2, text: "The" },
    } },
  };
  page = { ...page, messages: [...latest, durable] };
  await transport.history(id);
  await sending;
  const completed = transport.session(id).messages;
  expect(completed.map(({ id }) => id)).toEqual([...transcript, existing, durable].map(({ id }) => id));
  expect(completed.at(-1)).toMatchObject({ renderKey: provisional, content: durable.text });
  page = stale;
  await transport.history(id);
  const refreshed = transport.session(id).messages;
  expect(refreshed[0]).toBe(completed[0]);
  expect(refreshed.at(-1)).toBe(completed.at(-1));
  expect(refreshed).toHaveLength(longTranscriptSize + 2);
});

it("keeps both same-turn replies and their independent keys through partial history and settlement", async () => {
  let page = history();
  const user = { ...page.messages[0]!, turn_id: "multi-turn" };
  const first = { ...page.messages[1]!, id: "a1", turn_id: user.turn_id, text: "First answer" };
  const second = { ...first, id: "saved-a2", seq: 3, text: "Second answer, continued" };
  page = { ...page, messages: [user] };
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const cancelled = vi.fn();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; }, cancel: cancelled }))
    : json(page);
  const transport = new NyxAgentTransport();
  const sending = transport.send(id, "Question", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  controller.enqueue(sseBytes(
    { ...runningStatus, turn_id: user.turn_id },
    { event: "message.started", message_id: "a1", role: "assistant" },
    { event: "block.started", message_id: "a1", block_id: "b1", index: 0, block: { type: "text", block_id: "b1", text: first.text } },
    { event: "message.completed", message_id: "a1" },
    { event: "message.started", message_id: "a2", role: "assistant" },
    { event: "block.started", message_id: "a2", block_id: "b2", index: 0, block: { type: "text", block_id: "b2", text: "Second answer" } },
  ));
  const replies = () => transport.session(id).messages.filter((row) => row.role === "assistant");
  await vi.waitFor(() => expect(replies().map(({ id }) => id)).toEqual(["a1", "a2"]));
  const keys = replies().map((row) => row.renderKey);
  expect(keys.every(Boolean)).toBe(true);
  expect(new Set(keys).size).toBe(2);
  expect(replies().map((row) => row.status)).toEqual(["complete", "streaming"]);

  page = { ...page, messages: [user, first] };
  await transport.history(id);
  expect(replies().map(({ id }) => id)).toEqual(["a1", "a2"]);
  expect(replies().map((row) => row.renderKey)).toEqual(keys);
  expect(cancelled).not.toHaveBeenCalled();
  controller.enqueue(sseBytes({ event: "block.delta", block_id: "b2", text: ", continued", cursor: 7 }));
  await vi.waitFor(() => expect(replies().at(-1)?.content).toBe(second.text));

  page = { ...page, messages: [user, first, second] };
  await transport.history(id);
  await sending;
  expect(replies().map(({ id }) => id)).toEqual(["a1", "saved-a2"]);
  expect(replies().map((row) => row.renderKey)).toEqual(keys);
});

it("keeps a running turn's reader when the first reply is saved before the second starts", async () => {
  let page = history();
  const user = page.messages[0]!;
  const first = { ...page.messages[1]!, id: "a1", text: "First" };
  const second = { ...first, id: "a2", seq: 3, text: "Second" };
  page = { ...page, messages: [user] };
  let controller!: ReadableStreamDefaultController<Uint8Array>;
  const cancelled = vi.fn();
  globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
    ? new Response(new ReadableStream({ start(value) { controller = value; }, cancel: cancelled }))
    : json(page);
  const transport = new NyxAgentTransport();
  const sending = transport.send(id, "Question", vi.fn());
  await vi.waitFor(() => expect(controller).toBeDefined());
  controller.enqueue(sseBytes(
    runningStatus,
    { event: "message.started", message_id: first.id, role: "assistant" },
    { event: "block.started", message_id: first.id, block_id: "b1", index: 0, block: { type: "text", block_id: "b1", text: first.text } },
    { event: "message.completed", message_id: first.id },
  ));
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.content).toBe(first.text));
  const key = transport.session(id).messages.at(-1)?.renderKey;
  page = { ...page, conversation: { ...page.conversation, active_turn: {
    turn_id: first.turn_id, started_at: start, activities: [], attachments: [],
  } }, messages: [user, first] };
  await transport.history(id);
  expect(cancelled).not.toHaveBeenCalled();
  expect(transport.session(id).messages.at(-1)?.renderKey).toBe(key);
  controller.enqueue(sseBytes(
    { event: "message.started", message_id: second.id, role: "assistant", cursor: 5 },
    { event: "block.started", message_id: second.id, block_id: "b2", index: 0, block: { type: "text", block_id: "b2", text: second.text }, cursor: 6 },
  ));
  await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.id).toBe(second.id));
  page = { ...page, conversation: { ...page.conversation, active_turn: null }, messages: [user, first, second] };
  await transport.history(id);
  await sending;
  expect(cancelled).toHaveBeenCalledOnce();
  expect(transport.session(id).messages.slice(-2).map(({ id }) => id)).toEqual([first.id, second.id]);
});

it("keeps an explicit second checkpoint on reconnect when only the first reply is durable", async () => {
  const page = history();
  const first = page.messages[1]!;
  page.conversation.active_turn = {
    turn_id: first.turn_id, started_at: start, activities: [], attachments: [],
    reply: { message_id: "a2", block_id: "b2", cursor: 6, text: "Second is streaming" },
  };
  globalThis.__nyxidAssistantHttpMock = () => json(page);
  const transport = new NyxAgentTransport();
  await transport.history(id);
  await transport.history(id);
  expect(transport.session(id).messages.slice(-2).map(({ id, content }) => ({ id, content }))).toEqual([
    { id: first.id, content: first.text }, { id: "a2", content: "Second is streaming" },
  ]);
});

describe("reply persistence and turn settlement", () => {
  const activeTurn = (turn_id = "turn") => ({ turn_id, started_at: start, activities: [], attachments: [] });
  const checkpoint = (message_id: string, block_id: string, cursor: number, text: string) => ({
    ...activeTurn(), reply: { message_id, block_id, cursor, text },
  });
  const block = (message_id: string, block_id: string, text: string, cursor: number) => ({
    event: "block.started", message_id, block_id, index: 0, block: { type: "text", block_id, text }, cursor,
  });

  it.each([false, true])("keeps a reloaded turn active with an already saved reply (checkpoint %s)", async (hasCheckpoint) => {
    const page = history();
    const running = hasCheckpoint ? checkpoint("a", "b1", 4, "Answer") : activeTurn();
    page.conversation.active_turn = running;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => json(endpoint.includes("before_seq=")
      ? { ...page, conversation: { ...page.conversation, active_turn: null }, messages: [] } : page);
    const transport = new NyxAgentTransport();
    await transport.history(id);
    await transport.history(id, 1);
    expect(transport.isRunning(id)).toBe(true);
    expect(transport.getActiveTurnId(id)).toBe("turn");
    expect(transport.session(id).status).toBe("streaming");
    expect(transport.session(id).messages.filter((row) => row.id === "a")).toHaveLength(1);

    page.conversation.active_turn = null;
    await transport.history(id);
    page.conversation.active_turn = running;
    await transport.history(id);
    expect(transport.isRunning(id)).toBe(false);
  });

  it("recovers a missing second reply start and replays its buffered deltas", async () => {
    const page = history();
    page.messages = page.messages.slice(0, 1);
    let reader!: ReadableStreamDefaultController<Uint8Array>;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
      ? new Response(new ReadableStream({ start(controller) { reader = controller; } })) : json(page);
    const transport = new NyxAgentTransport();
    const sending = transport.send(id, "Question", vi.fn());
    await vi.waitFor(() => expect(reader).toBeDefined());
    page.conversation.active_turn = checkpoint("a1", "b1", 8, "Late first checkpoint");
    reader.enqueue(sseBytes(runningStatus,
      { event: "message.started", message_id: "a1", role: "assistant" }, block("a1", "b1", "First answer", 3),
      { event: "message.completed", message_id: "a1" }, block("a2", "b2", "Second", 6),
      { event: "block.delta", block_id: "b2", text: " answer", cursor: 7 }));
    const answers = () => transport.session(id).messages.filter((row) => row.role === "assistant");
    await vi.waitFor(() => expect(transport.getHistory(id)).toBeDefined());
    expect(answers().map((row) => row.content)).toEqual(["First answer"]);
    page.conversation.active_turn = checkpoint("a2", "wrong-block", 9, "Wrong block");
    await transport.history(id);
    expect(answers().map((row) => row.content)).toEqual(["First answer"]);
    page.conversation.active_turn = checkpoint("a2", "b2", 5, "Checkpoint before the block");
    await transport.history(id);
    expect(answers().map((row) => row.content)).toEqual(["First answer"]);
    page.conversation.active_turn = checkpoint("a2", "b2", 6, "Second");
    await transport.history(id);
    expect(answers().map((row) => row.content)).toEqual(["First answer", "Second answer"]);
    expect(new Set(answers().map((row) => row.renderKey)).size).toBe(2);
    page.conversation.active_turn = checkpoint("a1", "b1", 9, "Late first checkpoint");
    await transport.history(id);
    reader.enqueue(sseBytes(
      { event: "block.delta", block_id: "b2", text: " answer", cursor: 7 },
      { event: "block.delta", block_id: "b2", text: " continues", cursor: 8 }));
    await vi.waitFor(() => expect(answers().map((row) => row.content)).toEqual(["First answer", "Second answer continues"]));
    reader.enqueue(sseBytes({ event: "turn.completed", turn_id: "turn", status: "completed", error: null, cursor: 9 }));
    await sending;
  });

  it.each([true, false])("settles a stalled gap reader from the exact second reply in idle history (first refresh: %s)", async (firstRefresh) => {
    const page = history();
    const user = page.messages[0]!;
    const first = { ...page.messages[1]!, id: "a1", text: "First answer" };
    const second = { ...first, id: "a2", seq: 3, text: "Second answer" };
    page.messages = [user, first];
    let reader!: ReadableStreamDefaultController<Uint8Array>;
    const cancelled = vi.fn();
    const reads = vi.fn(() => json(page));
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
      ? new Response(new ReadableStream({ start(controller) { reader = controller; }, cancel: cancelled }))
      : reads();
    const transport = new NyxAgentTransport();
    const sending = transport.send(id, "Question", vi.fn());
    void sending.catch(() => undefined);
    await vi.waitFor(() => expect(reader).toBeDefined());
    reader.enqueue(sseBytes(runningStatus,
      { event: "message.started", message_id: first.id, role: "assistant" },
      block(first.id, "b1", first.text, 3), { event: "message.completed", message_id: first.id }));
    const firstReply = () => transport.session(id).messages.find((row) => row.id === first.id);
    await vi.waitFor(() => expect(firstReply()?.content).toBe(first.text));
    const firstKey = firstReply()?.renderKey;
    expect(firstKey).toBeDefined();

    if (firstRefresh) page.messages = [user, first, second];
    reader.enqueue(sseBytes(block(second.id, "b2", "Partial", 6)));
    await vi.waitFor(() => expect(transport.getHistory(id)).toBeDefined());
    expect(reads).toHaveBeenCalled();
    if (!firstRefresh) {
      expect(cancelled).not.toHaveBeenCalled();
      for (const mismatched of [
        { ...second, id: "other-reply" },
        { ...second, turn_id: "other-turn" },
        { ...second, via: "voice" as const },
      ]) {
        page.messages = [user, first, mismatched];
        await transport.history(id);
        expect(cancelled).not.toHaveBeenCalled();
      }

      page.messages = [user, first, second];
      page.conversation.active_turn = activeTurn();
      await transport.history(id);
      expect(cancelled).not.toHaveBeenCalled();
      page.conversation.active_turn = null;
      await transport.history(id, 2);
      expect(cancelled).not.toHaveBeenCalled();
      await transport.history(id);
    }
    expect(cancelled).toHaveBeenCalledOnce();
    await sending;

    const replies = () => transport.session(id).messages.filter((row) => row.role === "assistant");
    const settled = replies();
    expect(settled.map(({ id, content, status }) => [id, content, status])).toEqual([
      [first.id, first.text, "complete"], [second.id, second.text, "complete"],
    ]);
    expect(settled[0]?.renderKey).toBe(firstKey);
    expect(settled[1]?.renderKey).toBe(`${firstKey}:${second.id}`);
    page.conversation.active_turn = checkpoint(second.id, "b2", 6, "Partial");
    page.messages = [user, first];
    await transport.history(id);
    expect(transport.isRunning(id)).toBe(false);
    expect(replies()).toEqual(settled);
  });

  it.each([
    ["completed", "completed_text", false], ["failed", "error", false], ["cancelled", "stopped", false],
    ["completed", "completed_text", true], ["failed", "error", true], ["cancelled", "stopped", true],
  ] as const)("retains terminal %s as %s when the final read fails: %s", async (status, outcome, fails) => {
    const page = history();
    page.messages = page.messages.map((row) => ({ ...row, turn_id: "prior", error_code: "cancelled" }));
    let reader!: ReadableStreamDefaultController<Uint8Array>;
    let failHistory = false;
    let indexTurn = activeTurn();
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => {
      if (endpoint.endsWith("/turns")) return new Response(new ReadableStream({ start(controller) { reader = controller; } }));
      if (endpoint.includes("/conversations?")) return json({ conversations: [{ ...page.conversation, active_turn: indexTurn }], next_cursor: null });
      return failHistory ? json({}, 503) : json(page);
    };
    const transport = new NyxAgentTransport();
    await transport.history(id);
    const sending = transport.send(id, "Question", vi.fn());
    await vi.waitFor(() => expect(reader).toBeDefined());
    reader.enqueue(sseBytes(runningStatus, { event: "message.started", message_id: "a1", role: "assistant" }, block("a1", "b1", "First", 3)));
    await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.content).toBe("First"));
    page.conversation.active_turn = checkpoint("a1", "b1", 3, "First");
    await transport.history(id);
    failHistory = fails;
    reader.enqueue(sseBytes({ event: "turn.completed", turn_id: "turn", status, error: null, cursor: 4 }));
    await sending;
    expect(transport.session(id).status).toBe(outcome);
    expect(transport.isRunning(id)).toBe(false);
    expect(transport.getActiveTurnId(id)).toBeUndefined();
    expect(transport.session(id).messages.some((row) => row.status === "streaming")).toBe(false);
    failHistory = false;
    await transport.list();
    await transport.history(id);
    expect(transport.session(id).status).toBe(outcome);
    expect(transport.isRunning(id)).toBe(false);
    indexTurn = activeTurn("next-turn");
    await transport.list();
    expect(transport.isRunning(id)).toBe(true);
    expect(transport.getActiveTurnId(id)).toBe("next-turn");
    indexTurn = activeTurn();
    await transport.list();
    await transport.history(id);
    expect(transport.getActiveTurnId(id)).toBe("next-turn");
    await expect(transport.send(id, "Duplicate", vi.fn())).rejects.toThrow("already active");
  });

  it("leaves the next stream mounted when the previous final history read returns", async () => {
    const page = history();
    const readers: ReadableStreamDefaultController<Uint8Array>[] = [];
    let finish!: (response: Response) => void;
    globalThis.__nyxidAssistantHttpMock = ({ endpoint }) => endpoint.endsWith("/turns")
      ? new Response(new ReadableStream({ start(controller) { readers.push(controller); } }))
      : readers.length === 1 ? new Promise<Response>((resolve) => { finish = resolve; }) : json(page);
    const transport = new NyxAgentTransport();
    const first = transport.send(id, "First", vi.fn());
    await vi.waitFor(() => expect(readers).toHaveLength(1));
    readers[0]!.enqueue(sseBytes(runningStatus,
      { event: "message.started", message_id: "a1", role: "assistant" }, block("a1", "b1", "First answer", 3),
      { event: "turn.completed", turn_id: "turn", status: "completed", error: null, cursor: 4 }));
    await vi.waitFor(() => expect(finish).toBeDefined());
    expect(transport.session(id).messages.at(-1)).toMatchObject({ content: "First answer", status: "complete" });
    const second = transport.send(id, "Second", vi.fn());
    await vi.waitFor(() => expect(readers).toHaveLength(2));
    readers[1]!.enqueue(sseBytes({ ...runningStatus, turn_id: "next" },
      { event: "message.started", message_id: "a2", role: "assistant" }, block("a2", "b2", "Second", 3)));
    await vi.waitFor(() => expect(transport.getActiveTurnId(id)).toBe("next"));
    finish(json({ ...page, conversation: { ...page.conversation, active_turn: activeTurn() } }));
    await first;
    readers[1]!.enqueue(sseBytes({ event: "block.delta", block_id: "b2", text: " answer", cursor: 4 }));
    await vi.waitFor(() => expect(transport.session(id).messages.at(-1)?.content).toBe("Second answer"));
    expect(transport.getActiveTurnId(id)).toBe("next");
    readers[1]!.enqueue(sseBytes({ event: "turn.completed", turn_id: "next", status: "completed", error: null, cursor: 5 }));
    await second;
  });
});
