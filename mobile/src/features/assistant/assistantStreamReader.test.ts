import assert from "node:assert/strict";
import test from "node:test";
import { readAssistantResponse } from "./assistantStreamReader";
import { readTurnSubscription } from "../../../../shared/assistantTurnResume";
import type { AssistantTurnEvent } from "./assistantTypes";

const conversationId = `nyxa-${"a".repeat(32)}`;
const encoder = new TextEncoder();
const frame = (event: AssistantTurnEvent) =>
  encoder.encode(`data: ${JSON.stringify(event)}\n\n`);
const start: AssistantTurnEvent = {
  event: "turn.status",
  cursor: 1,
  conversation_id: conversationId,
  turn_id: "turn-1",
  status: "running",
};
const terminal: AssistantTurnEvent = {
  event: "turn.completed",
  cursor: 3,
  turn_id: "turn-1",
  status: "completed",
  error: null,
};

test("a replica miss recovers the saved cursor and then reads the live terminal once", async () => {
  const controller = new AbortController();
  const headers = { "X-NyxID-Turn-Id": "turn-1", "content-type": "text/event-stream" };
  const seen: number[] = [];
  let cursor = 0;
  const requests: string[] = [];
  await readTurnSubscription(new Response(frame(start), { headers }), {
    signal: controller.signal,
    position: () => ({ conversation: conversationId, cursor }),
    open: async (url) => {
      requests.push(url);
      if (requests.length === 1) throw { statusCode: 409 };
      return new Response(frame(terminal), { headers });
    },
    refresh: async () => { cursor = 2; },
    read: (body) => readAssistantResponse(body, (event) => {
      cursor = event.cursor;
      seen.push(cursor);
    }, controller),
  });
  assert.deepEqual(seen, [1, 3]);
  assert.deepEqual(requests, [1, 2].map((after) =>
    `/assistant/nyxagent/conversations/${conversationId}/turns/turn-1/events?after_cursor=${after}`));
});

test("abort or denied access ends retries", async () => {
  for (const denied of [false, true]) {
    const controller = new AbortController();
    let requests = 0;
    const headers = { "X-NyxID-Turn-Id": "turn-1" };
    await assert.rejects(readTurnSubscription(new Response(frame(start), { headers }), {
      signal: controller.signal,
      position: () => ({ conversation: conversationId, cursor: 1 }),
      open: async () => {
        requests++;
        throw Object.assign(new Error("denied"), { statusCode: 403 });
      },
      refresh: async () => assert.fail(),
      read: async () => {
        if (!denied) setTimeout(() => controller.abort(), 0);
        throw new Error("lost stream");
      },
    }));
    assert.equal(requests, denied ? 1 : 0);
  }
});

test("terminal SSE waits for native completion without canceling the body", async () => {
  let cancelled = 0;
  let closeError: unknown;
  let nativeCompleted = false;
  const events: AssistantTurnEvent[] = [];
  const controller = new AbortController();
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(frame(start));
      stream.enqueue(frame(terminal));
      // Expo emits this separately from the terminal data. Canceling its
      // reader first makes this queued controller.close() throw on native.
      setImmediate(() => {
        try {
          stream.close();
          nativeCompleted = true;
        } catch (cause) {
          closeError = cause;
        }
      });
    },
    cancel() {
      cancelled++;
    },
  });
  await readAssistantResponse(body, (event) => events.push(event), controller);
  assert.deepEqual(events, [start, terminal]);
  assert.equal(nativeCompleted, true);
  assert.equal(closeError, undefined);
  assert.equal(cancelled, 0);
  assert.equal(controller.signal.aborted, false);
  assert.equal(body.locked, false);
});

test("split UTF-8 deltas arrive before EOF and post-terminal frames are ignored", async () => {
  let finish: (() => void) | undefined;
  const events: AssistantTurnEvent[] = [];
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(frame(start));
      const delta = frame({
        event: "block.delta",
        cursor: 2,
        block_id: "block-1",
        text: "你好",
      });
      for (const byte of delta) stream.enqueue(new Uint8Array([byte]));
      finish = () => {
        stream.enqueue(frame(terminal));
        stream.enqueue(
          frame({
            event: "turn.notice",
            cursor: 4,
            code: "ignored-after-terminal",
            message: "Ignored trailing frame",
          }),
        );
        stream.close();
      };
    },
  });
  const reading = readAssistantResponse(
    body,
    (event) => events.push(event),
    new AbortController(),
  );
  await new Promise<void>((resolve) => setImmediate(resolve));
  assert.equal(events.length, 2);
  assert.equal(events[1]?.event, "block.delta");
  const delta = events[1];
  assert.ok(delta && "text" in delta);
  assert.equal(delta.text, "你好");
  finish!();
  await reading;
  assert.deepEqual(
    events.map((event) => event.event),
    ["turn.status", "block.delta", "turn.completed"],
  );
});

test("backend Stop's cancelled terminal drains without a local request abort", async () => {
  const events: AssistantTurnEvent[] = [];
  const controller = new AbortController();
  let nativeCompleted = false;
  const cancelled: AssistantTurnEvent = {
    ...terminal,
    status: "cancelled",
    error: { code: "cancelled", message: "Turn cancelled." },
  };
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(frame(start));
      stream.enqueue(frame(cancelled));
      setImmediate(() => {
        stream.close();
        nativeCompleted = true;
      });
    },
  });
  await readAssistantResponse(body, (event) => events.push(event), controller);
  assert.deepEqual(events, [start, cancelled]);
  assert.equal(nativeCompleted, true);
  assert.equal(controller.signal.aborted, false);
  assert.equal(body.locked, false);
});

test("a terminal transport error does not abort an already errored native response", async () => {
  const controller = new AbortController();
  const events: AssistantTurnEvent[] = [];
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(frame(start));
      stream.enqueue(frame(terminal));
      setImmediate(() => stream.error(new Error("Native cleanup failed")));
    },
  });
  await readAssistantResponse(body, (event) => events.push(event), controller);
  assert.deepEqual(events, [start, terminal]);
  assert.equal(controller.signal.aborted, false);
  assert.equal(body.locked, false);
});

test("truncated EOF remains uncertain without a second cancel", async () => {
  let cancelled = 0;
  const controller = new AbortController();
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(frame(start));
      stream.close();
    },
    cancel() {
      cancelled++;
    },
  });
  await assert.rejects(
    readAssistantResponse(body, () => undefined, controller),
    /may still be working/,
  );
  assert.equal(cancelled, 0);
  assert.equal(controller.signal.aborted, false);
  assert.equal(body.locked, false);
});

test("request abort ends unfinished reading without also canceling the body", async () => {
  let cancelled = 0;
  let errors = 0;
  const controller = new AbortController();
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(frame(start));
      controller.signal.addEventListener("abort", () => {
        errors++;
        stream.error(new Error("Native request aborted"));
      });
    },
    cancel() {
      cancelled++;
    },
  });
  await assert.rejects(
    readAssistantResponse(body, () => controller.abort(), controller),
    /Native request aborted/,
  );
  assert.equal(errors, 1);
  assert.equal(cancelled, 0);
  assert.equal(body.locked, false);
});

test("invalid SSE aborts its request once and releases the reader", async () => {
  let aborted = 0;
  let cancelled = 0;
  const controller = new AbortController();
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(
        encoder.encode(
          'data: {"event":"turn.status","cursor":1,"conversation_id":"wrong"}\n\n',
        ),
      );
      controller.signal.addEventListener("abort", () => {
        aborted++;
        stream.error(new Error("Native request aborted"));
      });
    },
    cancel() {
      cancelled++;
    },
  });
  await assert.rejects(
    readAssistantResponse(body, () => undefined, controller),
  );
  assert.equal(aborted, 1);
  assert.equal(cancelled, 0);
  assert.equal(body.locked, false);
});

test("SSE read deadline reports timeout only before the terminal event", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  for (const completed of [false, true]) {
    let timeouts = 0;
    const controller = new AbortController();
    const body = new ReadableStream<Uint8Array>({
      start(stream) {
        if (completed) stream.enqueue(frame(terminal));
        controller.signal.addEventListener("abort", () =>
          stream.error(new Error("aborted")),
        );
      },
    });
    const read = readAssistantResponse(
      body,
      () => {},
      controller,
      () => {
        timeouts++;
      },
    );
    await new Promise<void>((resolve) => setImmediate(resolve));
    context.mock.timers.tick(completed ? 5000 : 135000);
    if (completed) await read;
    else await assert.rejects(read);
    assert.equal(timeouts, completed ? 0 : 1);
  }
});
