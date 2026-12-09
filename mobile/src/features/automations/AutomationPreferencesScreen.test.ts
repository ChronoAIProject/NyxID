import assert from "node:assert/strict";
import test from "node:test";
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
