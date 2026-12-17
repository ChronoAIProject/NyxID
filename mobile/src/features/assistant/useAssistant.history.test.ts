import assert from "node:assert/strict";
import { getEventListeners } from "node:events";
import test from "node:test";
import { URL, fileURLToPath } from "node:url";
import { deferred, hookHarness } from "./assistantHookTestHarness";
import { liveReplyText } from "./assistantStream";
import { HISTORY_UNAVAILABLE } from "./assistantHistoryCompat";
import {
  ASSISTANT_HISTORY_TIMEOUT_MS,
  withAssistantHistoryDeadline,
} from "./assistantHistoryRequest";
import {
  acknowledgementSchema,
  historySchema,
  type AssistantHistory,
  type AssistantTurnEvent,
} from "./assistantTypes";
import type { useAssistant } from "./useAssistant";
import type { streamAssistantTurn } from "../../lib/api/assistantApi";

const CHAT = `nyxa-${"a".repeat(32)}`;
const OTHER = `nyxa-${"b".repeat(32)}`;
const DATE = "2026-11-10T00:00:00Z";

function savedHistory(id = CHAT): AssistantHistory {
  return historySchema.parse({
    conversation: {
      id,
      title: "Saved QA conversation",
      model: "nyxagent/chat",
      created_at: DATE,
      last_message_at: DATE,
      message_count: 10,
      active_turn: null,
    },
    messages: Array.from({ length: 10 }, (_, index) => ({
      id: `message-${index}`,
      seq: index + 1,
      turn_id: `turn-${Math.floor(index / 2)}`,
      role: index % 2 ? "assistant" : "user",
      text: `QA message ${index}`,
      status: "completed",
      error_code: null,
      created_at: DATE,
      attachments:
        index === 0
          ? [0, 1].map((attachment) => ({
              id: `attachment-${attachment}`,
              content_type: "image/png",
              size: 128,
              label: "QA image",
            }))
          : [],
    })),
    before_seq: null,
  });
}

function setup(options: {
  decide?: typeof import("../../lib/api/assistantApi").assistantApi.decide;
  stream?: typeof streamAssistantTurn;
} = {}) {
  let focused = true;
  let route: string | undefined = CHAT;
  let accountEpoch = 1;
  let stateChanged: ((state: string) => void) | undefined;
  let networkChanged:
    | ((state: { isConnected: boolean; isInternetReachable: boolean }) => void)
    | undefined;
  let invalidate: ((id: string) => Promise<unknown>) | undefined;
  const terminal = deferred<void>();
  const mutations: string[] = [];
  const stream: typeof streamAssistantTurn = options.stream ?? (async (
    _input,
    _onEvent,
    _controller,
    onAdmitted,
  ) => {
    mutations.push("send");
    onAdmitted?.();
    await terminal.promise;
  });
  let poll: (() => void) | undefined;
  const requests: {
    id: string;
    before?: number;
    signal: AbortSignal;
    pending: ReturnType<typeof deferred<AssistantHistory>>;
  }[] = [];
  const h = hookHarness<ReturnType<typeof useAssistant>>(
    {
      "./useAssistantLiveRefresh": {
        useAssistantLiveRefresh: (
          _active: boolean,
          _id: string | undefined,
          _paused: boolean,
          refresh: (id: string) => Promise<unknown>,
        ) => {
          invalidate = refresh;
        },
      },
      "../../lib/auth/authEpoch": { getAuthEpoch: () => accountEpoch },
      "react-native": {
        AppState: {
          currentState: "active",
          addEventListener: (_name: string, callback: typeof stateChanged) => {
            stateChanged = callback;
            return { remove() {} };
          },
        },
      },
      "@react-navigation/native": { useIsFocused: () => focused },
      "@react-native-community/netinfo": {
        addEventListener: (callback: typeof networkChanged) => {
          networkChanged = callback;
          return () => {};
        },
      },
      "@tanstack/react-query": {
        useQuery: () => ({
          data: {
            agents: [
              { id: "nyxbot", kind: "nyxbot", status: "idle", can_use: true },
            ],
          },
        }),
      },
      "../../lib/api/agentsApi": { agentsApi: {} },
      "../../lib/api/assistantApi": {
        assistantApi: {
          history: (id: string, before?: number, signal?: AbortSignal) => {
            assert.ok(signal, "history reads carry their cancellation signal");
            const pending = deferred<AssistantHistory>();
            requests.push({ id, before, signal, pending });
            return pending.promise;
          },
          list: async () => ({ conversations: [], next_cursor: null }),
          decide: options.decide ?? (async () => ({ status: "denied" })),
          decideApproval: async () => {
            mutations.push("approval");
          },
          stop: async () => {
            mutations.push("stop");
          },
        },
        streamAssistantTurn: stream,
      },
    },
    // Model the single Error realm used by the application and its API modules.
    { Error, setInterval(callback: () => void) { poll = callback; return 1; }, clearInterval() { poll = undefined; } },
  );
  const hook = h.load(
    fileURLToPath(new URL("./useAssistant.ts", import.meta.url)),
  ).useAssistant as typeof useAssistant;
  h.mount(() => hook(route));
  return {
    h,
    requests,
    mutations,
    terminal,
    poll: () => { assert.ok(poll, "history polling is active"); poll(); },
    invalidate() {
      assert.ok(invalidate, "live history invalidation is subscribed");
      return invalidate(CHAT);
    },
    request(index: number) {
      const request = requests[index];
      assert.ok(request, `history request ${index} was dispatched`);
      return request;
    },
    foreground(active: boolean) {
      stateChanged?.(active ? "active" : "background");
      h.flush();
    },
    focus(value: boolean) {
      focused = value;
      h.render();
    },
    online(value: boolean) {
      networkChanged?.({ isConnected: value, isInternetReachable: value });
      h.flush();
    },
    route(id?: string) {
      route = id;
      h.render();
    },
    changeAccount() {
      accountEpoch += 1;
      h.render();
    },
  };
}

for (const stalledStage of ["headers", "body"] as const) {
  test(`history deadline bounds stalled ${stalledStage}, including ignored abort`, async (context) => {
    context.mock.timers.enable({ apis: ["setTimeout"] });
    const controller = new AbortController();
    const headers = deferred<{ text: () => Promise<string> }>();
    const body = deferred<string>();
    const read = withAssistantHistoryDeadline(controller, async () => {
      const response = await headers.promise;
      return response.text();
    });
    if (stalledStage === "body") headers.resolve({ text: () => body.promise });
    await new Promise<void>((resolve) => setImmediate(resolve));
    const rejected = assert.rejects(read, {
      name: "HistoryRequestTimeoutError",
      message: HISTORY_UNAVAILABLE,
    });
    context.mock.timers.tick(ASSISTANT_HISTORY_TIMEOUT_MS - 1);
    assert.equal(controller.signal.aborted, false);
    context.mock.timers.tick(1);
    await rejected;
    assert.equal(controller.signal.aborted, true);
    assert.deepEqual(getEventListeners(controller.signal, "abort"), []);
    headers.resolve({ text: () => body.promise });
    body.reject(new Error("late private response failure"));
    await new Promise<void>((resolve) => setImmediate(resolve));
  });
}

test("a saved conversation times out, exits its skeleton and can retry all messages and attachments", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  context.after(() => x.h.unmount());
  await x.h.settle();
  assert.equal(x.requests.length, 1, "initial lifecycle reads share one GET");
  assert.equal(x.h.value().loading, true);
  context.mock.timers.tick(ASSISTANT_HISTORY_TIMEOUT_MS);
  await x.h.settle();
  assert.equal(x.request(0).signal.aborted, true);
  assert.equal(x.h.value().loading, false);
  assert.equal(x.h.value().error, HISTORY_UNAVAILABLE);
  const retry = x.h.value().recover();
  x.h.flush();
  assert.equal(x.h.value().loading, true);
  assert.equal(x.h.value().error, undefined);
  x.request(1).pending.resolve(savedHistory());
  await retry;
  await x.h.settle();
  assert.equal(x.h.value().loading, false);
  assert.equal(x.h.value().error, undefined);
  assert.equal(x.h.value().history?.messages.length, 10);
  assert.equal(
    x.h.value().history?.messages.flatMap((message) => message.attachments)
      .length,
    2,
  );
  context.mock.timers.tick(ASSISTANT_HISTORY_TIMEOUT_MS);
  assert.equal(
    x.request(1).signal.aborted,
    false,
    "successful reads clear timers",
  );
});

test("manual recovery replaces a hung initial read and owns loading completion before the old read settles", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  context.after(() => x.h.unmount());
  const old = x.request(0);
  const retry = x.h.value().recover();
  assert.equal(old.signal.aborted, true);
  x.request(1).pending.resolve(savedHistory());
  await retry;
  await x.h.settle();
  assert.equal(x.h.value().loading, false);
  old.pending.reject(new Error("late old failure"));
  await x.h.settle();
  assert.equal(x.h.value().error, undefined);
  assert.equal(x.h.value().history?.messages.length, 10);
});

for (const lifecycle of ["foreground", "focus", "network"] as const) {
  test(`${lifecycle} restoration cancels a stalled read and reloads authoritative history`, async (context) => {
    context.mock.timers.enable({ apis: ["setTimeout"] });
    const x = setup();
    context.after(() => x.h.unmount());
    const old = x.request(0);
    const change =
      lifecycle === "foreground"
        ? x.foreground
        : lifecycle === "focus"
          ? x.focus
          : x.online;
    change(false);
    await x.h.settle();
    assert.equal(old.signal.aborted, true);
    assert.equal(x.requests.length, 1);
    change(true);
    await x.h.settle();
    assert.equal(x.requests.length, 2);
    x.request(1).pending.resolve(savedHistory());
    await x.h.settle();
    assert.equal(x.h.value().loading, false);
    assert.equal(x.h.value().error, undefined);
    old.pending.reject(new Error("late background failure"));
    await x.h.settle();
    assert.equal(x.h.value().error, undefined);
  });
}

test("a hung or failed chat never prevents switching chats or returning home", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  context.after(() => x.h.unmount());
  const old = x.request(0);
  x.route(OTHER);
  await x.h.settle();
  assert.equal(old.signal.aborted, true);
  assert.equal(x.h.value().conversationId, OTHER);
  assert.equal(x.h.value().loading, true);
  old.pending.resolve(savedHistory());
  await x.h.settle();
  assert.equal(x.h.value().history, undefined);
  assert.equal(
    x.h.value().loading,
    true,
    "old completion cannot release new loading",
  );
  context.mock.timers.tick(ASSISTANT_HISTORY_TIMEOUT_MS);
  await x.h.settle();
  assert.equal(x.h.value().loading, false);
  assert.equal(x.h.value().error, HISTORY_UNAVAILABLE);
  x.route();
  await x.h.settle();
  assert.equal(x.h.value().conversationId, undefined);
  assert.equal(x.h.value().loading, false);
  assert.equal(x.h.value().error, undefined);
});

test("account change or unmount cancels history without admitting late results or errors", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  for (const boundary of ["account", "unmount"] as const) {
    const x = setup();
    const request = x.request(0);
    if (boundary === "account") x.changeAccount();
    else x.h.unmount();
    await x.h.settle();
    assert.equal(request.signal.aborted, true);
    request.pending.resolve(savedHistory());
    await x.h.settle();
    assert.equal(x.h.value().history, undefined);
    assert.equal(x.h.value().error, undefined);
    if (boundary === "account") {
      await x.h.value().recover();
      assert.equal(
        x.requests.length,
        1,
        "old-account screen cannot issue new reads",
      );
      x.h.unmount();
    }
  }
});

test("paging history keeps existing rows and releases its own loading on timeout", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  context.after(() => x.h.unmount());
  const page = savedHistory();
  page.before_seq = 5;
  page.messages = page.messages.filter((message) => message.seq >= 5);
  x.request(0).pending.resolve(page);
  await x.h.settle();
  const earlier = x.h.value().loadOlder();
  x.h.flush();
  assert.equal(x.h.value().loadingOlder, true);
  assert.equal(x.request(1).before, 5);
  context.mock.timers.tick(ASSISTANT_HISTORY_TIMEOUT_MS);
  assert.equal(await earlier, false);
  await x.h.settle();
  assert.equal(x.h.value().loadingOlder, false);
  assert.equal(x.h.value().history?.messages.length, 6);
  assert.equal(x.h.value().error, HISTORY_UNAVAILABLE);
  const retry = x.h.value().loadOlder();
  const olderPage = savedHistory();
  olderPage.messages = olderPage.messages.filter((message) => message.seq < 5);
  x.request(2).pending.resolve(olderPage);
  assert.equal(await retry, true);
  await x.h.settle();
  assert.equal(x.h.value().history?.messages.length, 10);
  assert.equal(x.h.value().history?.before_seq, null);
});

test("paging history reports when the response does not prepend rows", async (context) => {
  const x = setup();
  context.after(() => x.h.unmount());
  const page = savedHistory();
  page.before_seq = 5;
  page.messages = page.messages.filter((message) => message.seq >= 5);
  x.request(0).pending.resolve(page);
  await x.h.settle();
  const earlier = x.h.value().loadOlder();
  x.request(1).pending.resolve({ ...page, messages: [], before_seq: null });
  assert.equal(await earlier, false);
  await x.h.settle();
  assert.equal(x.h.value().history?.messages[0]?.seq, 5);
  assert.equal(x.h.value().history?.before_seq, null);
});

for (const choice of ["allow", "deny"] as const) {
  test(`a committed ${choice} remains decided when history refresh fails and releases other cards`, async (context) => {
    const card = acknowledgementSchema.parse({
      id: "d9428888-122b-41e1-85c5-61cd3cbb3210",
      kind: "action", status: "pending", summary: "Create the issue",
      service_slug: "github", service_name: "GitHub", tool_name: "create_issue",
      created_at: DATE, expires_at: "2099-01-01T00:00:00Z",
    });
    let writes = 0;
    const decided = { ...card, status: choice === "allow" ? "allowed" as const : "denied" as const, continuation_owner: "server" as const };
    const x = setup({ decide: async () => { writes++; return decided; } });
    context.after(() => x.h.unmount());
    const page = savedHistory();
    page.acknowledgements = [card];
    x.request(0).pending.resolve(page);
    await x.h.settle();

    const decision = x.h.value().decide(card.id, choice);
    // Observe rejection without leaving an unhandled promise while asserting UI.
    const outcome = decision.then(() => "committed", () => "failed");
    await x.h.settle();
    assert.equal(x.h.value().history?.acknowledgements[0]?.status, decided.status);
    assert.equal(x.h.value().deciding, undefined, "a history read cannot lock other decisions");
    x.request(1).pending.reject(new Error("History refresh unavailable"));
    assert.equal(await outcome, "committed", "a read failure cannot undo a successful decision");
    await x.h.settle();
    assert.equal(x.h.value().history?.acknowledgements[0]?.status, decided.status);
    assert.equal(writes, 1, "reconciliation never resends the decision");
  });
}

test("a refused confirmation stays pending and retryable without refreshing or claiming success", async (context) => {
  const request = deferred<ReturnType<typeof acknowledgementSchema.parse>>();
  const x = setup({ decide: async () => request.promise });
  context.after(() => x.h.unmount());
  const page = savedHistory();
  page.acknowledgements = [acknowledgementSchema.parse({
    id: "d9428888-122b-41e1-85c5-61cd3cbb3210",
    kind: "action", status: "pending", summary: "Create the issue",
    service_slug: "github", service_name: "GitHub", tool_name: "create_issue",
    created_at: DATE, expires_at: "2099-01-01T00:00:00Z",
  })];
  x.request(0).pending.resolve(page);
  await x.h.settle();
  const decision = x.h.value().decide(page.acknowledgements[0]!.id, "allow");
  await assert.rejects(x.h.value().decide(page.acknowledgements[0]!.id, "deny"), /Please wait/);
  const rejected = assert.rejects(decision, /Decision refused/);
  request.reject(new Error("Decision refused"));
  await rejected;
  await x.h.settle();
  assert.equal(x.h.value().history?.acknowledgements[0]?.status, "pending");
  assert.equal(x.h.value().deciding, undefined);
  assert.equal(x.requests.length, 1);
});

test("a committed proxy approval leaves the pending cards even when history refresh fails", async (context) => {
  const x = setup();
  context.after(() => x.h.unmount());
  const page = savedHistory();
  page.approvals = [{ id: "approval", service_name: "GitHub", summary: "Create the issue", expires_at: "2099-01-01T00:00:00Z" }];
  x.request(0).pending.resolve(page);
  await x.h.settle();
  const decision = x.h.value().decideApproval("approval", true);
  const outcome = decision.then(() => "committed", () => "failed");
  await x.h.settle();
  assert.equal(x.h.value().history?.approvals.length, 0);
  assert.equal(x.h.value().deciding, undefined);
  x.request(1).pending.reject(new Error("History refresh unavailable"));
  assert.equal(await outcome, "committed");
  await x.h.settle();
  assert.deepEqual(x.mutations, ["approval"]);
});

test("a decision invalidates a pending snapshot instead of sharing the pre-decision read", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  context.after(() => x.h.unmount());
  x.request(0).pending.resolve(savedHistory());
  await x.h.settle();
  const refresh = x.h.value().recover();
  const stale = x.request(1);
  const decision = x.h.value().decide("confirmation", "deny");
  await x.h.settle();
  assert.equal(stale.signal.aborted, true);
  const latest = savedHistory();
  latest.conversation.title = "After decision";
  x.request(2).pending.resolve(latest);
  await decision;
  await refresh;
  await x.h.settle();
  stale.pending.resolve(savedHistory());
  await x.h.settle();
  assert.equal(x.h.value().history?.conversation.title, "After decision");
  assert.equal(x.h.value().deciding, undefined);
  assert.equal(x.h.value().error, undefined);
});

for (const boundary of ["stop", "approval", "send", "live"] as const) {
  test(`${boundary} reconciliation replaces a pre-write snapshot and ignores its late result`, async (context) => {
    context.mock.timers.enable({ apis: ["setTimeout"] });
    const x = setup();
    context.after(() => x.h.unmount());
    const before = savedHistory();
    if (boundary === "stop") {
      before.conversation.active_turn = {
        turn_id: "running",
        started_at: DATE,
        activities: [],
        attachments: [],
      };
    }
    if (boundary === "approval") {
      before.approvals = [
        {
          id: "approval",
          service_name: "QA service",
          summary: "QA confirmation",
          expires_at: new Date(Date.now() + 60_000).toISOString(),
        },
      ];
    }
    x.request(0).pending.resolve(before);
    await x.h.settle();
    const sent =
      boundary === "send" ? x.h.value().send("QA message") : undefined;
    x.h.flush();
    const refresh = x.h.value().recover();
    const stale = x.request(1);
    const operation =
      boundary === "stop"
        ? x.h.value().stop()
        : boundary === "approval"
          ? x.h.value().decideApproval("approval", true)
          : boundary === "live"
            ? x.invalidate()
            : sent;
    if (boundary === "send") x.terminal.resolve();
    await x.h.settle();
    assert.equal(
      stale.signal.aborted,
      true,
      "authoritative reconciliation cannot reuse the pre-write GET",
    );
    const latest = savedHistory();
    latest.conversation.title = "Saved after change";
    x.request(2).pending.resolve(latest);
    await operation;
    await refresh;
    await x.h.settle();
    assert.equal(x.h.value().history?.conversation.title, "Saved after change");
    assert.equal(x.h.value().history?.conversation.active_turn, null);
    assert.equal(x.h.value().history?.approvals.length, 0);
    assert.equal(x.h.value().sending, false);
    assert.equal(x.h.value().mutating, false);
    assert.equal(x.h.value().deciding, undefined);
    stale.pending.resolve(before);
    await x.h.settle();
    assert.equal(x.h.value().history?.conversation.title, "Saved after change");
    assert.equal(x.h.value().error, undefined);
    assert.deepEqual(x.mutations, boundary === "live" ? [] : [boundary]);
  });
}

test("a live replacement of initial history exposes its own timeout and retry action", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  context.after(() => x.h.unmount());
  const initial = x.request(0);
  const replacement = assert.rejects(x.invalidate(), {
    name: "HistoryRequestTimeoutError",
    message: HISTORY_UNAVAILABLE,
  });
  await x.h.settle();
  assert.equal(initial.signal.aborted, true);
  assert.equal(x.h.value().loading, true);
  context.mock.timers.tick(ASSISTANT_HISTORY_TIMEOUT_MS);
  await replacement;
  await x.h.settle();
  assert.equal(x.h.value().loading, false);
  assert.equal(x.h.value().history, undefined);
  assert.equal(x.h.value().error, HISTORY_UNAVAILABLE);
  const retry = x.h.value().recover();
  x.request(2).pending.resolve(savedHistory());
  await retry;
  await x.h.settle();
  assert.equal(x.h.value().history?.messages.length, 10);
  assert.equal(x.h.value().loading, false);
  assert.equal(x.h.value().error, undefined);
});


test("a parsed owner-chat approval cannot submit either decision from the mobile hook", async (context) => {
  const x = setup();
  context.after(x.h.unmount);
  await x.h.settle();
  const page = savedHistory();
  const bound = {id: "owner-chat-review", service_name: "Ledger", summary: "Exact row write", expires_at: "2099-01-01", decision_destination: "originating_owner_chat"};
  page.approvals = historySchema.parse({...page, approvals: [bound]}).approvals;
  x.request(0).pending.resolve(page);
  await x.h.settle();
  assert.equal(x.h.value().history?.approvals[0]?.decision_destination, "originating_owner_chat");
  for (const approved of [false,true]) await assert.rejects(x.h.value().decideApproval(bound.id, approved), /original private chat/);
  assert.deepEqual(x.mutations, []);
});


test("a completed reply keeps polling after failed and non-matching history reads", async () => {
  const turnId = "requires-persistence";
  const x = setup({ stream: async (_request, emit, _controller, admitted) => {
    admitted?.();
    emit({ event: "turn.status", conversation_id: CHAT, turn_id: turnId, status: "running", cursor: 1 });
    emit({ event: "message.started", role: "assistant", message_id: "live", cursor: 2 });
    emit({ event: "block.started", message_id: "live", block_id: "b", index: 0, block: { type: "text", block_id: "b", text: "Complete reply" }, cursor: 3 });
    emit({ event: "turn.completed", turn_id: turnId, status: "completed", error: null, cursor: 4 });
  } });
  const page = savedHistory(CHAT);
  x.request(0).pending.resolve(page);
  await x.h.settle();
  const sending = x.h.value().send("Question");
  await x.h.settle();
  x.request(1).pending.reject(new Error("Temporary history failure"));
  await sending;
  await x.h.settle();
  assert.equal(x.h.value().sending, false);
  assert.equal(x.h.value().live?.terminal, "completed");

  x.poll();
  x.request(2).pending.resolve(page);
  await x.h.settle();
  assert.equal(x.h.value().live?.terminal, "completed");
  x.poll();
  const reply = { ...page.messages[0]!, id: "durable", turn_id: turnId, role: "assistant" as const, text: "Complete reply" };
  x.request(3).pending.resolve({ ...page, messages: [reply] });
  await x.h.settle();
  assert.equal(x.h.value().history?.messages[0]?.id, reply.id);
  assert.throws(x.poll, /polling is active/);
  x.h.unmount();
});

function checkpoint(cursor: number, text: string) {
  const page = savedHistory();
  page.conversation.active_turn = {
    turn_id: "live-turn", started_at: DATE, activities: [], attachments: [],
    reply: { message_id: "live", block_id: "b", cursor, text },
  };
  return page;
}

async function openStream(context: test.TestContext) {
  let emit!: Parameters<typeof streamAssistantTurn>[1];
  let subscription!: NonNullable<Parameters<typeof streamAssistantTurn>[5]>;
  let signal!: AbortSignal;
  let posts = 0;
  const x = setup({ stream: async (_request, onEvent, controller, admitted, _timeout, resume) => {
    posts++;
    emit = onEvent;
    signal = controller.signal;
    subscription = resume!;
    admitted?.();
    controller.signal.addEventListener("abort", () => x.terminal.reject(new Error("Disconnected")));
    await x.terminal.promise;
  } });
  context.after(() => x.h.unmount());
  x.request(0).pending.resolve(savedHistory());
  await x.h.settle();
  const sending = x.h.value().send("Question");
  const delta = (cursor: number, text: string) =>
    emit({ event: "block.delta", cursor, block_id: "b", text });
  emit({ event: "turn.status", conversation_id: CHAT, turn_id: "live-turn", status: "running", cursor: 1 });
  emit({ event: "message.started", role: "assistant", message_id: "live", cursor: 2 });
  emit({ event: "block.started", message_id: "live", block_id: "b", index: 0, block: { type: "text", block_id: "b", text: "" }, cursor: 3 });
  emit({ event: "turn.notice", code: "retrying", message: "Retry", cursor: 4 });
  delta(5, "I ");
  delta(6, "found");
  delta(7, " ");
  assert.equal(x.requests.length, 1);
  delta(9, "issues.");
  assert.equal(x.request(1).id, CHAT);
  return { ...x, sending, delta, subscription, signal, posts: () => posts, text: () => liveReplyText(x.h.flush().live!) };
}

for (const outcome of ["saved cancellation", "live cancellation", "connection loss"] as const) {
  test(`an accepted Stop handles ${outcome} through the reply reader`, async (context) => {
    let emit!: Parameters<typeof streamAssistantTurn>[1];
    let signal!: AbortSignal;
    const x = setup({ stream: async (_request, onEvent, controller, admitted) => {
      emit = onEvent;
      signal = controller.signal;
      admitted?.(CHAT, "live-turn");
      signal.addEventListener("abort", () => x.terminal.reject(new Error("Reader aborted")), { once: true });
      await x.terminal.promise;
    } });
    context.after(() => x.h.unmount());
    x.request(0).pending.resolve(savedHistory());
    await x.h.settle();
    const sending = x.h.value().send("Question");
    emit({ event: "turn.status", conversation_id: CHAT, turn_id: "live-turn", status: "running", cursor: 1 });
    const stopping = x.h.flush().stop();
    await x.h.settle();
    const running = savedHistory();
    running.conversation.active_turn = {
      turn_id: "live-turn", started_at: DATE, activities: [], attachments: [],
    };
    const saved = savedHistory();
    saved.messages.push({
      ...saved.messages.at(-1)!, id: "cancelled-reply", role: "assistant", turn_id: "live-turn",
      status: "failed", error_code: "cancelled", text: "",
    });
    x.request(1).pending.resolve(outcome === "saved cancellation" ? saved : running);
    await stopping;
    assert.equal(signal.aborted, false);
    assert.equal(x.h.flush().error, undefined);
    if (outcome === "connection loss") {
      x.terminal.reject(new Error("Connection lost before the terminal frame"));
    } else {
      emit({ event: "turn.completed", turn_id: "live-turn", status: "cancelled", error: null, cursor: 2 });
      assert.equal(x.h.flush().live?.terminal, "cancelled");
      x.terminal.resolve();
    }
    await x.h.settle();
    const { error, interrupted, recoveryRequired } = x.h.value();
    if (outcome === "connection loss") {
      assert.match(error ?? "", /Connection interrupted/);
      assert.equal(interrupted, true);
      assert.equal(recoveryRequired, true);
    } else {
      assert.equal(error, undefined);
      assert.equal(interrupted, false);
      assert.equal(recoveryRequired, false);
    }
    x.request(2).pending.resolve(saved);
    assert.equal(await sending, true);
    assert.equal(x.h.flush().recoveryRequired, false);
    assert.equal(x.h.value().error, undefined);
    assert.equal(x.h.value().interrupted, false);
    assert.deepEqual(x.mutations, ["stop"]);
  });
}

test("history requested before admission cannot replace the newly accepted turn", async (context) => {
  const admission = deferred<void>();
  let emit!: Parameters<typeof streamAssistantTurn>[1];
  let signal!: AbortSignal;
  const x = setup({ stream: async (_request, onEvent, controller, admitted) => {
    emit = onEvent;
    signal = controller.signal;
    await admission.promise;
    admitted?.(CHAT, "live-turn");
    await x.terminal.promise;
  } });
  context.after(() => x.h.unmount());
  x.request(0).pending.resolve(savedHistory());
  await x.h.settle();
  const beforeSend = x.invalidate();
  const first = x.request(1);
  const sending = x.h.value().send("Question");
  const duringSend = x.invalidate();
  const second = x.request(2);
  admission.resolve();
  await x.h.settle();
  assert.equal(first.signal.aborted, true);
  assert.equal(second.signal.aborted, true);
  const stale = checkpoint(12, "Previous reply");
  stale.conversation.active_turn!.turn_id = "previous-turn";
  first.pending.resolve(stale);
  second.pending.resolve(stale);
  await Promise.all([beforeSend, duringSend]);
  assert.equal(signal.aborted, false);
  emit({ event: "turn.status", conversation_id: CHAT, turn_id: "live-turn", status: "running", cursor: 1 });
  assert.equal(x.h.flush().live?.turnId, "live-turn");
  assert.equal(x.h.value().sending, true);
  emit({ event: "turn.completed", turn_id: "live-turn", status: "completed", error: null, cursor: 2 });
  x.terminal.resolve();
  await x.h.settle();
  x.request(3).pending.resolve(savedHistory());
  assert.equal(await sending, true);
});

test("an offline gap waits for a matching checkpoint before the next live delta", async (context) => {
  const x = await openStream(context);
  const reader = new AbortController();
  x.subscription.onReader!(reader);
  x.online(false);
  assert.ok(reader.signal.aborted);
  assert.equal(x.signal.aborted, false);
  const waiting = x.subscription.waitForConnection!(x.signal);
  assert.deepEqual({ ...x.subscription.position("live-turn") }, { conversation: CHAT, cursor: null });
  x.online(true);
  await waiting;
  x.requests.at(-1)!.pending.resolve(checkpoint(9, "I found two issues."));
  await x.h.settle();
  assert.equal(x.subscription.position("live-turn")?.cursor, 9);
  x.delta(9, "issues.");
  x.delta(10, " Fixed.");
  assert.equal(x.text(), "I found two issues. Fixed.");
  assert.equal(x.posts(), 1);
  assert.equal(x.subscription.position("live-turn")?.cursor, 10);
});

test("leaving the chat clears an offline wait and ignores a late replay", async (context) => {
  const x = await openStream(context);
  x.online(false);
  const listeners = getEventListeners(x.signal, "abort").length;
  const waiting = x.subscription.waitForConnection!(x.signal);
  x.route(OTHER);
  await waiting;
  assert.ok(x.signal.aborted);
  assert.equal(getEventListeners(x.signal, "abort").length, listeners);
  x.delta(8, "stale");
  assert.equal(x.h.flush().live, undefined);
  assert.equal(x.subscription.position("live-turn"), undefined);
});

test("a replacement turn ends the exact subscription", async (context) => {
  const x = await openStream(context);
  const page = checkpoint(12, "new reply");
  page.conversation.active_turn!.turn_id = "another-turn";
  x.request(1).pending.resolve(page);
  await x.h.settle();
  assert.ok(x.signal.aborted);
  assert.equal(await x.sending, true);
  assert.equal(x.h.value().live, undefined);
});

test("a same-cursor repair survives late duplicates and the next live delta", async (context) => {
  const x = await openStream(context);
  assert.equal(x.text(), "I found ");
  x.request(1).pending.resolve(checkpoint(9, "I found two issues."));
  await x.h.settle();
  assert.equal(x.text(), "I found two issues.");
  x.delta(8, "two ");
  x.delta(9, "issues.");
  x.delta(10, " Fixed.");
  assert.equal(x.text(), "I found two issues. Fixed.");
  assert.equal(x.requests.length, 2);
});

test("a stale poll holds the prefix and replay requests history again at the next gap", async (context) => {
  const x = await openStream(context);
  x.delta(10, " Both");
  x.delta(12, " fixed.");
  x.request(1).pending.resolve(checkpoint(7, "I found "));
  await x.h.settle();
  assert.equal(x.text(), "I found ");
  assert.equal(x.requests.length, 2);
  x.poll();
  x.request(2).pending.resolve(checkpoint(8, "I found two "));
  await x.h.settle();
  assert.equal(x.text(), "I found two issues. Both");
  x.request(3).pending.resolve(checkpoint(11, "I found two issues. Both are"));
  await x.h.settle();
  x.delta(13, " Done.");
  assert.equal(x.text(), "I found two issues. Both are fixed. Done.");
});

test("a delayed gap refresh cannot change a newly selected conversation", async (context) => {
  const x = await openStream(context);
  x.route(OTHER);
  await x.h.settle();
  assert.ok(x.request(1).signal.aborted);
  x.request(2).pending.resolve(savedHistory(OTHER));
  x.request(1).pending.resolve(checkpoint(9, "I found two issues."));
  await x.h.settle();
  assert.equal(x.h.value().history?.conversation.id, OTHER);
  assert.equal(x.h.value().history?.conversation.active_turn, null);
  assert.equal(x.h.value().live, undefined);
  assert.equal(x.posts(), 1);
});

test("a saved final reply closes a stalled gap reader without resending", async (context) => {
  const x = await openStream(context);
  const page = savedHistory();
  page.messages.push({ ...page.messages[1]!, seq: 11, id: "saved", turn_id: "live-turn", text: "I found two issues." });
  x.request(1).pending.resolve(page);
  await x.h.settle();
  assert.equal(x.h.value().sending, false);
  assert.equal(await x.sending, true);
  assert.equal(x.h.value().history?.messages.at(-1)?.text, "I found two issues.");
  assert.equal(x.h.value().live, undefined);
  assert.equal(x.h.value().error, undefined);
  assert.equal(x.h.value().recoveryRequired, false);
  assert.equal(x.posts(), 1);
});

test("a new chat recovers a lost initial status only from the streamed block", async (context) => {
  const x = setup({ stream: async (_request, emit, controller, admitted) => {
    admitted?.(OTHER);
    emit({ event: "block.delta", cursor: 9, block_id: "b", text: "issues." });
    controller.signal.addEventListener("abort", () => x.terminal.resolve());
    await x.terminal.promise;
  } });
  context.after(() => x.h.unmount());
  x.request(0).pending.resolve(savedHistory());
  await x.h.settle();
  x.route(undefined);
  void x.h.value().send("Question");
  await x.h.settle();
  assert.equal(x.request(1).id, OTHER);
  const unrelated = checkpoint(15, "Wrong reply");
  unrelated.conversation.id = OTHER;
  unrelated.conversation.active_turn!.reply!.block_id = "other-block";
  x.request(1).pending.resolve(unrelated);
  await x.h.settle();
  assert.equal(x.h.value().live?.turnId, undefined);
  x.poll();
  const matching = checkpoint(8, "I found two ");
  matching.conversation.id = OTHER;
  x.request(2).pending.resolve(matching);
  await x.h.settle();
  assert.equal(x.h.value().live?.turnId, "live-turn");
  assert.equal(liveReplyText(x.h.value().live!), "I found two issues.");
});
