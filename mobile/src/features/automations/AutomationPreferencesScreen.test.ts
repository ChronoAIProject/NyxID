import assert from "node:assert/strict";
import test from "node:test";
import { QueryClient, QueryObserver } from "@tanstack/react-query";
import { deferred } from "../assistant/assistantHookTestHarness";
import {
  preferencesFixture,
  setupAutomationPreferences,
} from "./automationPreferencesTestHarness";

test("dirty preferences register discard confirmation for all sheet exits", () => {
  const screen = setupAutomationPreferences();
  screen.field("Automation timezone", "Asia/Singapore");
  assert.equal(screen.guard?.discardOnClose?.title, "Discard changes?");
  assert.equal(screen.guard.disabled, false);
  screen.harness.unmount();
});

test("pending preferences block dismissal until a successful save releases guards", async () => {
  const response = deferred<unknown>();
  const screen = setupAutomationPreferences(() => response.promise);
  screen.field("Runs per hour", "45");
  screen.save();
  assert.equal(screen.guard?.disabled, true);
  assert.equal(screen.back, 0);
  response.resolve({ ...preferencesFixture, trigger_runs_per_hour: 45 });
  await screen.settle();
  assert.equal(screen.guard.disabled, false);
  assert.equal(screen.guard.discardOnClose, undefined);
  assert.equal(screen.back, 1);
  assert.deepEqual(JSON.parse(JSON.stringify(screen.patches)), [
    { trigger_runs_per_hour: 45 },
  ]);
  screen.harness.unmount();
});

test("a refused save keeps the draft and discard guard", async () => {
  const screen = setupAutomationPreferences(async () => {
    throw new Error("Fixture unavailable");
  });
  screen.field("Automation timezone", "Asia/Singapore");
  screen.save();
  await screen.settle();
  assert.equal(screen.guard?.disabled, false);
  assert(screen.guard.discardOnClose);
  assert.equal(screen.back, 0);
  assert(
    screen.flush().some((node) => node.props.message === "Fixture unavailable"),
  );
  screen.harness.unmount();
});
test("saved timezone updates the creation defaults for the same account epoch", async () => {
  const screen = setupAutomationPreferences();
  screen.field("Automation timezone", "Asia/Singapore");
  screen.save();
  await screen.settle();
  assert(
    screen.cacheWrites.some(
      ({ key, value }) =>
        JSON.stringify(key) ===
          JSON.stringify(["workspace", "automations", "settings", 1]) &&
        (value as { timezone?: string }).timezone === "Asia/Singapore",
    ),
  );
  screen.harness.unmount();
});

test("a creator settings read started before saving cannot replace the confirmed timezone", async () => {
  const client = new QueryClient();
  const screen = setupAutomationPreferences(undefined, client);
  const response = deferred<{ timezone: string }>();
  const queryKey = ["workspace", "automations", "settings", 1];
  const options = {
    queryKey,
    queryFn: ({ signal }: { signal: AbortSignal }) => {
      assert.equal(signal.aborted, false);
      return response.promise;
    },
    retry: false,
  };
  const observer = new QueryObserver(client, options);
  const unsubscribe = observer.subscribe(() => {});
  try {
    // The Automations list stays mounted behind the Settings sheet.
    observer.setOptions({ ...options, enabled: false });
    assert.equal(client.getQueryState(queryKey)?.fetchStatus, "fetching");
    screen.field("Automation timezone", "Asia/Singapore");
    screen.save();
    await screen.settle();
    assert.equal(observer.getCurrentResult().data?.timezone, "Asia/Singapore");
    assert.equal(screen.back, 1);
    response.resolve({ timezone: "UTC" });
    await screen.settle();
    assert.equal(observer.getCurrentResult().data?.timezone, "Asia/Singapore");
  } finally {
    response.resolve({ timezone: "UTC" });
    unsubscribe();
    screen.harness.unmount();
    client.clear();
  }
});

test("an account change during cache cancellation prevents publishing or leaving", async () => {
  const client = new QueryClient();
  const cancellation = deferred<void>();
  const cancelQueries = client.cancelQueries.bind(client);
  client.cancelQueries = async (...args) => {
    await cancelQueries(...args);
    await cancellation.promise;
  };
  const screen = setupAutomationPreferences(undefined, client);
  try {
    screen.field("Automation timezone", "Asia/Singapore");
    screen.save();
    await screen.settle();
    assert.equal(screen.pending, true);
    assert.equal(screen.cacheWrites.length, 0);
    screen.switchAccount();
    cancellation.resolve();
    await screen.settle();
    assert.equal(screen.pending, false);
    assert.equal(screen.cacheWrites.length, 0);
    assert.equal(screen.back, 0);
  } finally {
    cancellation.resolve();
    await screen.settle();
    screen.harness.unmount();
    client.clear();
  }
});

test("a previous account's save cannot update defaults or navigate the replacement account", async () => {
  const response = deferred<unknown>();
  const screen = setupAutomationPreferences(() => response.promise);
  screen.field("Automation timezone", "Asia/Singapore");
  screen.save();
  await screen.settle();
  screen.switchAccount();
  response.resolve({ ...preferencesFixture, timezone: "Asia/Singapore" });
  await screen.settle();
  assert.equal(screen.cacheWrites.length, 0);
  assert.equal(screen.back, 0);
  screen.harness.unmount();
});

test("invalid budgets retain the draft without sending a settings write", () => {
  const screen = setupAutomationPreferences();
  screen.field("Runs per hour", "0");
  screen.save();
  assert.equal(screen.patches.length, 0);
  assert(screen.guard.discardOnClose);
  assert.equal(screen.back, 0);
  screen.harness.unmount();
});
