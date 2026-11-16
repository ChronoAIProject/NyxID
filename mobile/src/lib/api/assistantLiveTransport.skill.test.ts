import assert from "node:assert/strict";
import test from "node:test";
import { runAssistantLive, type AssistantLiveEvent } from "./assistantLiveTransport";
import { refreshesConversation } from "../../features/assistant/assistantLiveRefreshTarget";

const encoder = new TextEncoder();
const frame = (event: object) => `data: ${JSON.stringify(event)}\n\n`;
const id = `nyxa-${"1".repeat(32)}`;

test("a skill frame reaches subscribers with identifiers and revision only, and a malformed one is ignored", async () => {
  const events: AssistantLiveEvent[] = [];
  const controller = new AbortController();
  const body = new ReadableStream<Uint8Array>({
    start(stream) {
      stream.enqueue(encoder.encode(frame({ type: "ready" })));
      stream.enqueue(encoder.encode(frame({ type: "skill", conversation_id: id, kind: "run", id: "run-1", revision: 4 })));
      stream.enqueue(encoder.encode(frame({ type: "skill", conversation_id: id })));
      stream.enqueue(encoder.encode(frame({ type: "resync" })));
    },
  });
  await runAssistantLive({
    connect: async () => ({
      headers: { get: (name: string) => (name === "content-type" ? "text/event-stream" : null) },
      body,
    }),
    signal: controller.signal,
    onStatus: () => {},
    onEvent: (event) => {
      events.push(event);
      if (event.type === "resync") controller.abort();
    },
  });
  assert.deepEqual(events, [
    { type: "ready" },
    { type: "skill", conversation_id: id, kind: "run", id: "run-1", revision: 4 },
    { type: "resync" },
  ]);
});

test("a skill frame refreshes only its own conversation's history", () => {
  const skill = { type: "skill", conversation_id: id, kind: "card", id: "c", revision: 2 } as const;
  assert.equal(refreshesConversation(skill, id), true);
  assert.equal(refreshesConversation(skill, `nyxa-${"2".repeat(32)}`), false);
  assert.equal(refreshesConversation({ type: "conversation", id, group_id: null, turn_id: null, messages: 1 }, id), true);
  assert.equal(refreshesConversation({ type: "notification", id: "n" }, id), false);
  assert.equal(refreshesConversation({ type: "resync" }, undefined), true);
});
