import assert from "node:assert/strict";
import test from "node:test";
import { createAutomationPreferencesApi } from "./automationPreferencesTransport";
import type { RequestOptions } from "./authenticatedTransport";

const settings = {
  timezone: null,
  schedule_minimum_minutes: 5,
  trigger_runs_per_hour: 30,
  trigger_runs_per_day: 300,
};

test("preferences read and save use the same owner settings route and save only supplied fields", async () => {
  const calls: Array<{ path: string; options?: RequestOptions }> = [];
  const api = createAutomationPreferencesApi(async (path, options) => {
    calls.push({ path, options });
    return { ...settings, notifications: {}, ...(options?.body as object) };
  });
  const guard = () => {};
  const signal = new AbortController().signal;
  assert.deepEqual(await api.get(guard, signal), settings);
  const patch = { timezone: "Asia/Shanghai", trigger_runs_per_hour: 9 };
  assert.deepEqual(await api.update(patch, guard), { ...settings, ...patch });
  assert.deepEqual(calls, [
    {
      path: "/assistant/nyxagent/settings",
      options: { signal, authorityGuard: guard },
    },
    {
      path: "/assistant/nyxagent/settings",
      options: {
        method: "PUT",
        body: patch,
        authorityGuard: guard,
        retryOnAuthFailure: false,
      },
    },
  ]);
});

test("invalid or unrelated settings cannot be written", async () => {
  const api = createAutomationPreferencesApi(async () =>
    assert.fail("unexpected request"),
  );
  const guard = () => {};
  for (const patch of [
    {},
    { timezone: "invalid" },
    { trigger_runs_per_hour: 0 },
    { trigger_runs_per_day: 3001 },
    { schedule_minimum_minutes: 4 },
    { schedule_minimum_minutes: 1441 },
    { trigger_runs_per_hour: 1.5 },
    { timezone: "UTC", notifications: {} },
  ]) {
    await assert.rejects(api.update(patch, guard));
  }
});
