import assert from "node:assert/strict";
import test from "node:test";
import {
  automationRunSchema,
  automationRunsCursorSchema,
  automationSchema,
  automationSettingsSchema,
  type CreateAutomationInput,
} from "./automationContracts";
import type { RequestOptions } from "../../lib/api/authenticatedTransport";
import { createAutomationsApi } from "../../lib/api/automationsTransport";

const id = "12345678-1234-4123-8123-123456789abc";
const otherId = "12345678-1234-4123-8123-123456789abd";
const trigger = {
  id,
  user_id: "owner",
  label: "Report",
  user_service_id: null,
  status: "active",
  source: "schedule",
  schedule: { kind: "at", at: "2026-10-01T00:00:00Z" },
  verification: { mode: "schedule" },
  delivery: { type: "notification" },
  inbound_url: null,
  created_at: "2026-10-01T00:00:00Z",
  updated_at: "2026-10-01T00:00:00Z",
};
const run = {
  id,
  scheduled_at: "2026-10-01T00:00:00Z",
  started_at: null,
  finished_at: null,
  outcome: "pending",
  reason: null,
  thread_id: null,
  duration_ms: null,
};
test("run detail requests one exact record and rejects a different one", async () => {
  const paths: string[] = [];
  const api = createAutomationsApi(async (path, options) => {
    paths.push(path);
    assert.equal(options?.method, "GET");
    return run;
  });
  assert.equal((await api.runDetail(otherId, id)).id, id);
  assert.deepEqual(paths, [`/triggers/${otherId}/runs/${id}`]);
  await assert.rejects(api.runDetail(otherId, otherId), /different run/);
  await assert.rejects(api.runDetail(otherId, "../other"));
  assert.equal(paths.length, 2);
});

test("parsers reject unknown status, deliveries, malformed timestamps and unbounded references", () => {
  assert.equal(automationSchema.safeParse(trigger).success, true);
  for (const change of [
    { status: "paused" },
    { delivery: { type: "email" } },
    { id: "invalid" },
    { next_run_at: "tomorrow" },
    { source: "scheduler" },
    { delivery: { type: "agent", conversation_id: "x".repeat(257) } },
  ])
    assert.equal(
      automationSchema.safeParse({ ...trigger, ...change }).success,
      false,
    );
  assert.equal(
    automationRunsCursorSchema.safeParse({
      before: "2026-10-01T00:00:00Z",
      before_id: "../secret",
    }).success,
    false,
  );
});

test("notification runs normalize the scheduler's empty thread sentinel in history and detail", async () => {
  const completed = {
    ...run,
    outcome: "completed",
    started_at: "2026-10-01T00:00:00Z",
    finished_at: "2026-10-01T00:00:01Z",
    duration_ms: 1000,
    thread_id: "",
  };
  const api = createAutomationsApi(async (path) =>
    path.endsWith("/runs")
      ? { runs: [completed], next_cursor: null }
      : { ...trigger, last_run: completed },
  );
  const history = await api.runs(id);
  const detail = await api.detail(id);
  assert.equal(history.runs[0]!.thread_id, null);
  assert.equal(detail.last_run!.thread_id, null);
  // The screen renders Open thread only when thread_id is truthy.
  assert.equal(
    history.runs.some((item) => !!item.thread_id),
    false,
  );
  assert.equal(
    automationRunSchema.parse({ ...completed, thread_id: "nyxa-real-thread" })
      .thread_id,
    "nyxa-real-thread",
  );
  for (const thread_id of ["has whitespace", "x".repeat(257)])
    assert.equal(
      automationRunSchema.safeParse({ ...completed, thread_id }).success,
      false,
    );
});

test("display settings read only the saved timezone and fall back when absent", () => {
  assert.deepEqual(automationSettingsSchema.parse({ access_mode: "nyxmode" }), {
    timezone: null,
  });
  assert.deepEqual(
    automationSettingsSchema.parse({
      timezone: "Asia/Shanghai",
      trigger_runs_per_day: 300,
    }),
    { timezone: "Asia/Shanghai" },
  );
  assert.equal(
    automationSettingsSchema.safeParse({ timezone: "invalid" }).success,
    false,
  );
});

test("automation reads use GET with exact cursor paths and request cancellation", async () => {
  const controller = new AbortController();
  const calls: { path: string; options: any }[] = [];
  const responses = [
    { triggers: [trigger] },
    { triggers: [] },
    trigger,
    {
      runs: [run],
      next_cursor: { before: run.scheduled_at, before_id: run.id },
    },
    { runs: [], next_cursor: null },
    { timezone: "UTC" },
  ];
  const api = createAutomationsApi(async (path, options) => {
    calls.push({ path, options });
    return responses.shift();
  });
  await api.list(controller.signal);
  await api.list(controller.signal, otherId);
  await api.detail(id, controller.signal);
  const page = await api.runs(id, undefined, controller.signal);
  await api.runs(id, page.next_cursor!, controller.signal);
  await api.settings(controller.signal);
  assert.deepEqual(
    calls.map((call) => call.path),
    [
      "/triggers",
      `/triggers?org_id=${otherId}`,
      `/triggers/${id}`,
      `/triggers/${id}/runs`,
      `/triggers/${id}/runs?before=2026-10-01T00%3A00%3A00Z&before_id=${id}`,
      "/assistant/nyxagent/settings",
    ],
  );
  for (const call of calls)
    assert.deepEqual(call.options, {
      method: "GET",
      signal: controller.signal,
    });
});

test("API rejects invalid identifiers and cursors before dispatch and fences wrong detail identity", async () => {
  let calls = 0;
  const api = createAutomationsApi(async () => {
    calls++;
    return { ...trigger, id: otherId };
  });
  await assert.rejects(api.detail("../elsewhere"));
  await assert.rejects(api.list(undefined, "invalid"));
  await assert.rejects(api.runs(id, { before: "invalid", before_id: id }));
  assert.equal(calls, 0);
  await assert.rejects(api.detail(id), /different automation/);
});

test("create, edit, status changes, manual runs, cancellation and delete match web without auth replay", async () => {
  const calls: { path: string; options?: RequestOptions }[] = [];
  const scheduledInput: CreateAutomationInput = {
    label: "Report",
    source: "schedule",
    schedule: { kind: "at", at: "2026-10-01T00:00:00Z" },
    verification: { mode: "schedule" },
    delivery: { type: "notification" },
  };
  const webhookInput: CreateAutomationInput = {
    label: "Webhook report",
    source: "webhook",
    verification: { mode: "hmac_sha256", header_name: "X-Example-Signature" },
    delivery: { type: "webhook", url: "https://example.com/reports" },
  };
  const metadata = {
    execution_outcome: "waiting",
    coordinator_deadline: run.scheduled_at,
    wait_kind: "coordinator",
    can_cancel: true,
    notification_delivery: {
      state: "pending",
      attempts: 0,
      reason: null,
      message: null,
      http_status: null,
      retry_at: null,
    },
  };
  const responses = [
    { trigger, secret: null, delivery_signing_secret: null },
    {
      trigger: { ...trigger, ...webhookInput, schedule: null },
      secret: "fixture-inbound",
      delivery_signing_secret: "fixture-outbound",
    },
    {
      trigger: { ...trigger, label: "New name" },
      delivery_signing_secret: null,
    },
    {
      trigger: { ...trigger, status: "disabled" },
      delivery_signing_secret: null,
    },
    { trigger, delivery_signing_secret: null },
    { ...run, ...metadata },
    {
      ...run,
      id: otherId,
      outcome: "skipped",
      reason: "cancelled",
      can_cancel: false,
    },
    { message: "Trigger deleted" },
  ];
  const api = createAutomationsApi(async (path, options) => {
    calls.push({ path, options });
    return responses.shift();
  });
  const context = {
    expectedAccountId: "owner",
    signal: new AbortController().signal,
    authorityGuard() {},
  };
  assert.equal((await api.create(scheduledInput, context)).trigger.id, id);
  const createdWebhook = await api.create(webhookInput, context);
  assert.equal(createdWebhook.secret, "fixture-inbound");
  assert.equal(createdWebhook.delivery_signing_secret, "fixture-outbound");
  assert.equal(
    (await api.update(id, { label: "New name" }, context)).trigger.label,
    "New name",
  );
  assert.equal(
    (await api.update(id, { status: "disabled" }, context)).trigger.status,
    "disabled",
  );
  assert.equal(
    (await api.update(id, { status: "active" }, context)).trigger.status,
    "active",
  );
  const queued = await api.runNow(id, context);
  assert.equal(queued.can_cancel, true);
  assert.equal(queued.execution_outcome, "waiting");
  assert.deepEqual(
    queued.notification_delivery,
    metadata.notification_delivery,
  );
  assert.equal((await api.cancelRun(id, otherId, context)).reason, "cancelled");
  assert.equal((await api.remove(id, context)).message, "Trigger deleted");
  assert.deepEqual(
    calls.map(({ path, options }) => [path, options?.method, options?.body]),
    [
      ["/triggers", "POST", scheduledInput],
      ["/triggers", "POST", webhookInput],
      [`/triggers/${id}`, "PATCH", { label: "New name" }],
      [`/triggers/${id}`, "PATCH", { status: "disabled" }],
      [`/triggers/${id}`, "PATCH", { status: "active" }],
      [`/triggers/${id}/run`, "POST", undefined],
      [`/triggers/${id}/runs/${otherId}/cancel`, "POST", undefined],
      [`/triggers/${id}`, "DELETE", undefined],
    ],
  );
  for (const { options } of calls) {
    assert.equal(options?.retryOnAuthFailure, false);
    assert.equal(options.expectedAccountId, context.expectedAccountId);
    assert.equal(options.signal, context.signal);
    assert.equal(options.authorityGuard, context.authorityGuard);
  }
});

test("automation writes reject wrong automation or run identity and exclude immutable fields", async () => {
  let calls = 0;
  const api = createAutomationsApi(async (path) => {
    calls++;
    return path.endsWith("/cancel")
      ? { ...run, id: otherId }
      : { trigger: { ...trigger, id: otherId }, delivery_signing_secret: null };
  });
  const invalid = { label: "New name", source: "webhook" as const };
  await assert.rejects(api.update(id, invalid));
  await assert.rejects(api.remove("../elsewhere"));
  await assert.rejects(api.cancelRun(id, "../elsewhere"));
  assert.equal(calls, 0);
  await assert.rejects(
    api.update(id, { label: "New name" }),
    /different automation/,
  );
  await assert.rejects(api.cancelRun(id, id), /different run/);
  assert.equal(calls, 2);
});

test("schedule previews and chat choices use existing authenticated web endpoints", async () => {
  const calls: { path: string; options?: RequestOptions }[] = [];
  const canPost = {
    id: "chat-postable",
    bot_label: "Work bot",
    title: "QA",
    allow_posts: true,
  };
  const cannotPost = {
    id: "chat-hidden",
    bot_label: "Work bot",
    title: "Private",
    allow_posts: false,
  };
  const api = createAutomationsApi(async (path, options) => {
    calls.push({ path, options });
    if (path === "/triggers/preview")
      return { next_runs: [trigger.schedule.at], description: "Once" };
    if (path.endsWith("/chats"))
      return {
        chats: [canPost, cannotPost, { id: "legacy", bot_label: "Bot" }],
      };
    return { channel_agents: [{ id: "work/bot" }] };
  });
  const signal = new AbortController().signal;
  const schedule = { kind: "at", at: trigger.schedule.at } as const;
  assert.deepEqual(await api.preview(schedule, signal), {
    next_runs: [trigger.schedule.at],
    description: "Once",
  });
  assert.deepEqual(await api.chats({ signal, expectedAccountId: "owner" }), [
    { ...canPost, kind: null },
  ]);
  assert.deepEqual(calls, [
    {
      path: "/triggers/preview",
      options: {
        signal,
        method: "POST",
        body: { schedule },
        retryOnAuthFailure: false,
      },
    },
    {
      path: "/assistant/nyxagent/channels",
      options: { signal, method: "GET", expectedAccountId: "owner" },
    },
    {
      path: "/assistant/nyxagent/channels/work%2Fbot/chats",
      options: { signal, method: "GET", expectedAccountId: "owner" },
    },
  ]);
});

test("webhook setup sends only the exact watch identity and binds the authenticated read", async () => {
  const calls: { path: string; options?: RequestOptions }[] = [];
  const prefill = {
    label: "Webhook",
    instruction: "Send a reminder",
    agent_id: "fixture-agent",
    confirmation_policy: "changes",
    thread_policy: null,
  };
  const api = createAutomationsApi(async (path, options) => {
    calls.push({ path, options });
    return path.startsWith("/triggers/setup/")
      ? { ...prefill, secret: "unrecognized value" }
      : trigger;
  });
  const context = {
    expectedAccountId: "owner",
    signal: new AbortController().signal,
  };
  await assert.rejects(api.setup("../elsewhere", context));
  assert.deepEqual(await api.setup(id, context), prefill);
  await api.detail(id, context);
  assert.deepEqual(calls, [
    { path: `/triggers/setup/${id}`, options: { ...context, method: "GET" } },
    { path: `/triggers/${id}`, options: { ...context, method: "GET" } },
  ]);
});
