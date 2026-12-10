import assert from "node:assert/strict";
import test from "node:test";
import type { Automation } from "./automationContracts";
import {
  automationEditorDraft,
  automationEditorSchedule,
  createAutomationFromDraft,
  updateAutomationFromDraft,
} from "./automationEditorDraft";

const now = Date.parse("2026-12-10T00:00:00Z");
const scheduled: Automation = {
  id: "61010000-0000-4000-8000-000000000001",
  user_id: "owner",
  label: "Weekly summary",
  source: "schedule",
  schedule: {
    kind: "every",
    amount: 3,
    unit: "days",
    anchor: "2026-12-12T09:00:33+08:00",
    start: "2026-12-11T09:00:09+08:00",
    max_runs: 10,
    grace_seconds: 60,
  },
  overlap: "queue",
  status: "disabled",
  verification: { mode: "schedule" },
  delivery: {
    type: "assistant",
    agent_id: "nyxbot",
    instruction: "Summarize saved updates",
    thread_policy: "dedicated",
    deliver_to: { type: "chat", chat_id: "chat-a" },
  },
  user_service_id: null,
  inbound_url: null,
  created_at: "2026-12-10T00:00:00Z",
  updated_at: "2026-12-10T00:00:00Z",
};

test("renaming a scheduled automation sends only its changed name", () => {
  const initial = automationEditorDraft("America/Los_Angeles", scheduled);
  assert.deepEqual(
    updateAutomationFromDraft({ ...initial, label: "New title" }, initial),
    { label: "New title" },
  );
});

test("changing recurrence preserves precise instants and advanced schedule fields", () => {
  const initial = automationEditorDraft("America/Los_Angeles", scheduled);
  const update = updateAutomationFromDraft(
    { ...initial, amount: "4" },
    initial,
  );
  assert.deepEqual(JSON.parse(JSON.stringify(update)), {
    schedule: {
      ...scheduled.schedule,
      amount: 4,
    },
  });
});

test("creates a signed webhook with the owner's reviewed delivery options", () => {
  const initial = automationEditorDraft(
    "Asia/Shanghai",
    undefined,
    undefined,
    "nyxbot",
    now,
  );
  const input = createAutomationFromDraft({
    ...initial,
    label: " Deployment summary ",
    source: "webhook",
    verification: "hmac",
    delivery: "assistant",
    instruction: "Summarize the deployment event",
    destination: "chat",
    chat: "release-chat",
  });
  assert.deepEqual(input, {
    label: "Deployment summary",
    source: "webhook",
    verification: { mode: "hmac_sha256", header_name: "X-Hub-Signature-256" },
    delivery: {
      type: "assistant",
      agent_id: "nyxbot",
      instruction: "Summarize the deployment event",
      thread_policy: null,
      confirmation_policy: "changes",
      deliver_to: { type: "chat", chat_id: "release-chat" },
    },
    overlap: "skip",
  });
});

test("rejects invalid offsets and numeric syntax before sending a request", () => {
  const initial = automationEditorDraft("UTC", undefined, undefined, "", now);
  assert.throws(
    () =>
      automationEditorSchedule({
        ...initial,
        kind: "at",
        at: "2026-12-15T09:00",
      }),
    { field: "at" },
  );
  assert.throws(
    () =>
      automationEditorSchedule({ ...initial, kind: "every", amount: "1e2" }),
    { field: "amount" },
  );
  assert.throws(
    () =>
      automationEditorSchedule({
        ...initial,
        start: "2026-12-17T00:00:00Z",
        end: "2026-12-16T00:00:00Z",
      }),
    { field: "end" },
  );
});
