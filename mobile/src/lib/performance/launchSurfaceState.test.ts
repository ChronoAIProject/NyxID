import assert from "node:assert/strict";
import test from "node:test";
import { createLaunchMonitor, type LaunchTiming } from "./launchRuntime";
import { launchSurfaceState } from "./launchSurfaceState";
import { deferred } from "../../features/assistant/assistantHookTestHarness";

const tick = () => new Promise<void>((resolve) => setImmediate(resolve));

for (const target of ["content", "input"] as const) {
  test(`an intervening Modal invalidates a pending ${target} measurement even after it closes`, async (t) => {
    const pending = deferred<number>();
    let measure = () => pending.promise;
    const events: LaunchTiming[] = [];
    const launch = createLaunchMonitor({
      native: {
        getLaunchSnapshot: async () => ({
          launch_id: 1,
          startup_kind: "cold",
          origin_source: "ios_did_finish_launching",
        }),
        measureLaunchMilestone: () => measure(),
      },
      current: () => 1,
      begin: () => 1,
      coldGrant: async () => 1,
      submit: (_epoch, event) => events.push(event),
    });
    t.after(launch.reset);
    launch.splash();
    launch.shell("home", true);
    launch.state("active");
    await tick();
    const register = () => {
      const snapshot = launchSurfaceState.getSnapshot();
      const eligible = () =>
        !snapshot.covered && launchSurfaceState.getSnapshot() === snapshot;
      return target === "content"
        ? launch.content("home", "assistant_home_greeting", eligible)
        : launch.input({}, "chat_composer", eligible, async () => true);
    };
    const remove = register();
    await tick();
    const uncover = launchSurfaceState.cover();
    uncover();
    pending.resolve(600);
    await tick();
    assert.equal(events.length, 0);
    remove();
    measure = async () => 900;
    register();
    await tick();
    assert.equal(events.length, 1);
    assert.equal(events[0]?.duration_ms, 900);
    assert.equal(
      events[0]?.milestone,
      target === "content" ? "first_content_layout" : "interaction_ready",
    );
    register();
    await tick();
    assert.equal(events.length, 1);
  });
}

test("overlapping native surfaces release only their own coverage", () => {
  const first = launchSurfaceState.cover();
  const second = launchSurfaceState.cover();
  assert.equal(launchSurfaceState.getSnapshot().covered, true);
  first();
  first();
  assert.equal(launchSurfaceState.getSnapshot().covered, true);
  second();
  assert.equal(launchSurfaceState.getSnapshot().covered, false);
});
