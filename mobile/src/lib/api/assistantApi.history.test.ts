import assert from "node:assert/strict";
import { ApiError } from "./ApiError";
import test from "node:test";
import { readFileSync } from "node:fs";
import { URL, fileURLToPath } from "node:url";
import { hookHarness } from "../../features/assistant/assistantHookTestHarness";
import { HISTORY_UNAVAILABLE } from "../../features/assistant/assistantHistoryCompat";

const fixture = JSON.parse(readFileSync(new URL("../../../../frontend/src/lib/assistant/__fixtures__/retry-duplicate-history.json", import.meta.url), "utf8"));

test("a turn exposes the conversation header before SSE and refuses a mismatched header", async () => {
  const id = fixture.conversation.id;
  const order: string[] = [];
  const h = hookHarness({
    "./http": { requestAuthenticatedResponse: async () => new Response("", {
      headers: { "Content-Type": "text/event-stream", "X-NyxID-Conversation-Id": id },
    }) },
    "../../features/assistant/assistantStreamReader": { readAssistantResponse: async () => order.push("read") },
  });
  const { streamAssistantTurn } = h.load(fileURLToPath(new URL("./assistantApi.ts", import.meta.url))) as unknown as typeof import("./assistantApi");
  await streamAssistantTurn({ text: "Question" }, () => {}, new AbortController(), (value) => order.push(value!));
  assert.deepEqual(order, [id, "read"]);
  await assert.rejects(streamAssistantTurn(
    { text: "Question", conversationId: `nyxa-${"2".repeat(32)}` }, () => {}, new AbortController(),
  ), /conversation mismatch/);
  assert.deepEqual(order, [id, "read"]);
});

test("an idle reader times out without cancelling the turn or repeating its POST", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const id = fixture.conversation.id;
  const controller = new AbortController();
  const headers = {
    "Content-Type": "text/event-stream",
    "X-NyxID-Conversation-Id": id,
    "X-NyxID-Turn-Id": "turn",
  };
  const calls: string[] = [];
  let initialAborted = false;
  const h = hookHarness({
    "./http": { requestAuthenticatedResponse: async (path: string, options: RequestInit) => {
      calls.push(`${options.method} ${path}`);
      if (options.method === "POST") {
        return new Response(new ReadableStream({
          start(stream) {
            options.signal!.addEventListener("abort", () => {
              initialAborted = true;
              stream.error(new Error("read timed out"));
            });
          },
        }), { headers });
      }
      const end = { event: "turn.completed", turn_id: "turn", status: "completed", cursor: 1, error: null };
      return new Response(`data: ${JSON.stringify(end)}\n\n`, { headers });
    } },
  });
  const { streamAssistantTurn } = h.load(fileURLToPath(new URL("./assistantApi.ts", import.meta.url))) as unknown as typeof import("./assistantApi");
  const received: string[] = [];
  const operation = streamAssistantTurn({ text: "Question" }, (event) => received.push(event.event),
    controller, undefined, undefined, {
      position: () => ({ conversation: id, cursor: 0 }),
      refresh: async () => assert.fail("replay succeeds without a poll"),
    });
  await new Promise<void>((resolve) => setImmediate(resolve));
  context.mock.timers.tick(135_000);
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.ok(initialAborted);
  assert.equal(controller.signal.aborted, false);
  context.mock.timers.tick(300);
  await operation;
  assert.deepEqual(calls, [
    "POST /assistant/nyxagent/turns",
    `GET /assistant/nyxagent/conversations/${id}/turns/turn/events?after_cursor=0`,
  ]);
  assert.deepEqual(received, ["turn.completed"]);
});

test("2345 mobile history API sanitizes malformed history and recovers on GET without replay", async () => {
  let payload: unknown = { ...fixture, messages: [{ text: "private content" }] };
  const reads: string[] = [];
  const h = hookHarness({
    "./http": { requestJson: async (path: string, options?: { method?: string }) => {
      assert.equal(options?.method, undefined);
      reads.push(path);
      return payload;
    } },
  });
  const { assistantApi } = h.load(fileURLToPath(new URL("./assistantApi.ts", import.meta.url))) as unknown as typeof import("./assistantApi");
  await assert.rejects(assistantApi.history(fixture.conversation.id), { message: HISTORY_UNAVAILABLE });
  payload = fixture;
  const history = await assistantApi.history(fixture.conversation.id);
  assert.equal(history.conversation.active_turn?.activities[1]?.failure?.kind, "retry_duplicate_action");
  assert.equal(reads.length, 2);
  payload = { ...fixture, conversation: { ...fixture.conversation, id: `nyxa-${"2".repeat(32)}` } };
  await assert.rejects(assistantApi.history(fixture.conversation.id), { message: "Assistant conversation mismatch." });
});

for (const read of ["history", "index"] as const) {
  test(`2345 on 2365 keeps the response-error boundary before ${read} validation and GET recovery`, async () => {
    const { loadApiConsumers } = await import("./apiUrlTestHarness");
    const requests: string[] = [];
    let response = () => new Response(JSON.stringify(read === "history" ? fixture : { conversations: [fixture.conversation], next_cursor: null }));
    const { http } = loadApiConsumers({
      getApiBaseUrl: () => "https://api.test/api/v1",
      buildApiUrl: (path) => `https://api.test/api/v1${path}`,
    }, async (_url, init) => {
      requests.push(init?.method ?? "GET");
      return response();
    });
    const h = hookHarness({ "./http": http });
    const { assistantApi } = h.load(fileURLToPath(new URL("./assistantApi.ts", import.meta.url))) as unknown as typeof import("./assistantApi");
    const load = () => read === "history" ? assistantApi.history(fixture.conversation.id) : assistantApi.list();
    const valid = response;
    await load();
    for (const [status, body, message] of [
      [503, "<html>nginx private proxy page</html>", "NyxID is temporarily unavailable. Try again in a moment."],
      [502, "private upstream body", "NyxID is temporarily unavailable. Try again in a moment."],
      [200, "<html>nginx private proxy page</html>", "NyxID couldn't complete this request. Please try again."],
    ] as const) {
      response = () => new Response(body, { status });
      await assert.rejects(load(), { statusCode: status, message });
    }
    response = () => new Response(JSON.stringify({ messages: [{ text: "private validation data" }] }));
    await assert.rejects(load(), { message: HISTORY_UNAVAILABLE });
    const body = { error: "conflict", error_code: 1004, message: "Conflict: Request expired", details: { status: "expired" } };
    response = () => new Response(JSON.stringify(body), { status: 409 });
    await assert.rejects(load(), (error: unknown) => {
      assert.ok(error instanceof ApiError);
      assert.equal(error.statusCode, 409);
      assert.equal(error.errorKey, body.error);
      assert.equal(error.errorCode, body.error_code);
      assert.equal(error.message, body.message);
      assert.equal(JSON.stringify(error.details), JSON.stringify(body.details));
      return true;
    });
    response = valid;
    await load();
    assert.deepEqual(requests, Array(7).fill("GET"));
  });
}

test("model options use the saved thread's grants, page every platform model and read back the confirmed selection", async () => {
  const thread = { ...fixture.conversation, active_turn: null };
  const paths: string[] = [];
  const signal = new AbortController().signal;
  const h = hookHarness({
    "./http": {
      requestJson: async (
        path: string,
        options: {
          method?: string;
          body?: { model: string };
          signal?: AbortSignal;
        },
      ) => {
        paths.push(path);
        if (path.endsWith("/models"))
          return [{ id: "nyxagent/chat", label: "Chat", available: true }];
        if (path.includes("/platform-models?")) {
          const params = new URLSearchParams(path.split("?")[1]);
          assert.equal(params.get("conversation_id"), thread.id);
          assert.equal(options.signal, signal);
          const nextPage = params.has("after");
          if (nextPage) assert.equal(params.get("after"), "nyxid/a");
          return {
            models: [
              {
                id: nextPage ? "nyxid/b" : "nyxid/a",
                display_name: nextPage ? "B" : "A",
                availability: "request_dependent",
                retail_prices: [
                  {
                    available: true,
                    variant: nextPage ? { tier: "other" } : {},
                  },
                ],
              },
            ],
            next_after: nextPage ? null : "nyxid/a",
          };
        }
        if (path.endsWith("/model")) {
          assert.equal(
            path,
            `/assistant/nyxagent/conversations/${thread.id}/model`,
          );
          assert.equal(options.method, "PATCH");
          thread.model = options.body!.model;
          return thread;
        }
        assert.equal(
          path,
          `/assistant/nyxagent/conversations/${thread.id}?limit=50`,
        );
        return { ...fixture, conversation: thread };
      },
    },
  });
  const { assistantApi } = h.load(
    fileURLToPath(new URL("./assistantApi.ts", import.meta.url)),
  ) as unknown as typeof import("./assistantApi");
  assert.equal((await assistantApi.models(signal))[0]!.id, "nyxagent/chat");
  const rows = await assistantApi.platformModels({ conversationId: thread.id }, signal);
  assert.deepEqual(
    Array.from(rows, (row) => [row.id, row.available]),
    [
      ["nyxid/a", true],
      ["nyxid/b", false],
    ],
  );
  await assistantApi.changeModel(thread.id, rows[0]!.id);
  assert.equal(
    (await assistantApi.history(thread.id)).conversation.model,
    "nyxid/a",
  );
  assert.equal(paths.length, 5);
});

test("model selection refuses a mismatched confirmation or repeating platform cursor", async () => {
  const row = fixture.conversation;
  const h = hookHarness({
    "./http": {
      requestJson: async (path: string) =>
        path.includes("/platform-models?")
          ? { models: [], next_after: "repeat" }
          : row,
    },
  });
  const { assistantApi } = h.load(
    fileURLToPath(new URL("./assistantApi.ts", import.meta.url)),
  ) as unknown as typeof import("./assistantApi");
  await assert.rejects(
    assistantApi.changeModel(row.id, "nyxagent/other"),
    /confirm the model change/,
  );
  await assert.rejects(assistantApi.platformModels({ conversationId: row.id }), /load models/);
});

test("unsent platform model discovery sends only the effective agent scope", async () => {
  const signal = new AbortController().signal;
  const h = hookHarness({ "./http": { requestJson: async (path: string, options: { signal: AbortSignal }) => {
    const url = new URL(path, "https://api.example");
    assert.equal(url.pathname, "/assistant/nyxagent/platform-models");
    assert.equal(url.searchParams.get("agent_id"), "specialist");
    assert.equal(url.searchParams.has("conversation_id"), false);
    assert.equal(options.signal, signal);
    return { models: [], next_after: null };
  } } });
  const { assistantApi } = h.load(fileURLToPath(new URL("./assistantApi.ts", import.meta.url))) as unknown as typeof import("./assistantApi");
  assert.equal((await assistantApi.platformModels({ agentId: "specialist" }, signal)).length, 0);
});
