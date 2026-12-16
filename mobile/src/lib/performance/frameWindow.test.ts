import assert from "node:assert/strict";
import test from "node:test";
import {
  beginFrameWindow,
  createChatFrameObserver,
  safeFrameTiming,
  FRAME_WINDOW_MS,
} from "./frameWindow";
import { deferred } from "../../features/assistant/assistantHookTestHarness";
import type { FrameTiming } from "./nativePerformance";
const tick = () => new Promise<void>((resolve) => setImmediate(resolve));
const timing: FrameTiming = {
  measurement_source: "android_frame_metrics",
  duration_ms: 300,
  sample_count: 12,
  interval_p50_ms: 8,
  interval_p95_ms: 20,
  interval_max_ms: 35,
  over_budget_count: 1,
  dropped_callback_count: 2,
};
function setup(getPeakRssBytes?: () => Promise<number | null>) {
  let epoch: number | null = 7,
    visible = true;
  const started = deferred<boolean>(),
    stopped = deferred<FrameTiming | null>();
  const starts: string[] = [],
    stops: string[] = [],
    reports: unknown[] = [];
  const deps = {
    native: {
      getPeakRssBytes,
      startFrames: async (id: string) => {
        starts.push(id);
        return started.promise;
      },
      stopFrames: async (id: string) => {
        stops.push(id);
        return stopped.promise;
      },
      cancelFrames: async () => {},
    },
    begin: () => epoch,
    current: () => epoch,
    visible: () => visible,
    submit: (...args: unknown[]) => reports.push(args),
  };
  return {
    deps,
    started,
    stopped,
    starts,
    stops,
    reports,
    consent: (value: number | null) => {
      epoch = value;
    },
    visible: (value: boolean) => {
      visible = value;
    },
  };
}
test("unconsented samples never start native observers", () => {
  const x = setup();
  x.consent(null);
  beginFrameWindow("chat_drag", x.deps).stop();
  assert.deepEqual(x.starts, []);
});
test("late native admission is stopped after navigation and cannot cross a new permission epoch", async () => {
  const x = setup(),
    sample = beginFrameWindow("chat_drag_during_stream", x.deps);
  sample.stop(false);
  x.consent(8);
  x.started.resolve(true);
  await tick();
  assert.equal(x.stops.length, 1);
  x.stopped.resolve(timing);
  await tick();
  assert.deepEqual(x.reports, []);
});
test("completion rechecks consent and visibility and publishes only closed numeric properties", async () => {
  for (const transition of ["none", "revoke", "new-account", "hidden"]) {
    const x = setup(),
      sample = beginFrameWindow("chat_streaming", x.deps);
    x.started.resolve(true);
    await tick();
    sample.stop();
    if (transition === "revoke") x.consent(null);
    if (transition === "new-account") x.consent(8);
    if (transition === "hidden") x.visible(false);
    x.stopped.resolve({ ...timing, unexpected_text: "private" } as FrameTiming);
    await tick();
    assert.deepEqual(
      x.reports,
      transition === "none" ? [[7, "chat_streaming", timing]] : [],
    );
  }
});
test("the native window stops at ten seconds even when streaming stays active", async (context) => {
  context.mock.timers.enable({ apis: ["setTimeout"] });
  const x = setup();
  beginFrameWindow("chat_streaming", x.deps);
  x.started.resolve(true);
  await tick();
  context.mock.timers.tick(FRAME_WINDOW_MS);
  await tick();
  assert.equal(x.stops.length, 1);
  x.stopped.resolve(timing);
  await tick();
  assert.equal(x.reports.length, 1);
});
test("drag momentum and streaming overlap have distinct scenarios and navigation cancels both", () => {
  const reports: unknown[][] = [];
  const observer = createChatFrameObserver((scenario) => {
    reports.push(["start", scenario]);
    return { stop: (value = true) => reports.push(["stop", scenario, value]) };
  });
  observer.update({ visible: true, streaming: false, scope: "a" });
  observer.beginDrag();
  observer.update({ visible: true, streaming: true, scope: "a" });
  observer.endDrag();
  observer.momentumBegin();
  observer.momentumEnd();
  observer.update({ visible: true, streaming: true, scope: "b" });
  observer.cancel();
  assert.deepEqual(reports, [
    ["start", "chat_drag"],
    ["start", "chat_streaming"],
    ["stop", "chat_drag", true],
    ["start", "chat_drag_during_stream"],
    ["stop", "chat_drag_during_stream", true],
    ["stop", "chat_streaming", false],
    ["start", "chat_streaming"],
    ["stop", "chat_streaming", false],
  ]);
});
test("iOS cadence cannot claim callback drops and malformed summaries are refused", () => {
  assert.equal(
    safeFrameTiming({ ...timing, measurement_source: "ios_display_link" })
      ?.dropped_callback_count,
    undefined,
  );
  for (const invalid of [
    { sample_count: 0 },
    { interval_p95_ms: 40 },
    { duration_ms: 20000 },
    { over_budget_count: 13 },
    { interval_max_ms: NaN },
  ])
    assert.equal(safeFrameTiming({ ...timing, ...invalid }), null);
});
test("older native builds can return peak memory but only frame measurements are forwarded", () => {
  const { dropped_callback_count, ...common } = timing;
  const android = { ...common, observed_fps: 32.5, dropped_callback_count };
  const ios = {
    ...common,
    measurement_source: "ios_display_link",
    observed_fps: 60,
  } as const;
  for (const [expected, source] of [
    [android, "android_proc_status_vmhwm"],
    [ios, "ios_getrusage_maxrss"],
  ] as const) {
    const legacy = {
      ...expected,
      peak_rss_bytes: 84_934_656,
      peak_rss_source: source,
    };
    assert.deepEqual(safeFrameTiming(legacy), expected);
  }
  assert.deepEqual(
    safeFrameTiming({ ...timing, observed_fps: Infinity }),
    timing,
  );
});
test("only valid per-source severe stall counts are forwarded, including a measured zero", () => {
  const android = { ...timing, over_budget_count: 3, interval_max_ms: 1100 };
  const { dropped_callback_count, ...common } = android;
  const ios = { ...common, measurement_source: "ios_display_link" } as const;
  const both = { frozen_frame_count: 2, long_display_link_interval_count: 3 };
  assert.deepEqual(safeFrameTiming({ ...android, ...both }), { ...android, frozen_frame_count: 2 });
  assert.deepEqual(safeFrameTiming({ ...ios, ...both }), { ...ios, long_display_link_interval_count: 3 });
  for (const invalid of [-1, 0.5, Infinity, android.sample_count + 1]) {
    assert.deepEqual(safeFrameTiming({ ...android, frozen_frame_count: invalid }), android);
    assert.deepEqual(safeFrameTiming({ ...ios, long_display_link_interval_count: invalid }), ios);
  }
  assert.equal(safeFrameTiming({ ...timing, frozen_frame_count: 0 })?.frozen_frame_count, 0);
  assert.equal(safeFrameTiming(timing)?.frozen_frame_count, undefined);
});
test("a valid completed window reads process peak RSS once and tags its platform source", async () => {
  for (const [source, expected] of [
    ["android_frame_metrics", "android_proc_status_vmhwm"],
    ["ios_display_link", "ios_getrusage_maxrss"],
  ] as const) {
    let reads = 0;
    const x = setup(async () => { reads++; return 84_934_656; });
    beginFrameWindow("chat_streaming", x.deps).stop();
    x.started.resolve(true);
    x.stopped.resolve({ ...timing, measurement_source: source });
    await tick();
    const report = x.reports[0] as [number, string, FrameTiming];
    assert.equal(reads, 1);
    assert.equal(report[2].peak_rss_bytes, 84_934_656);
    assert.equal(report[2].peak_rss_source, expected);
  }
});

test("discarded windows skip RSS, and permission withdrawal during the OS read drops the sample", async () => {
  const pending = deferred<number | null>();
  let reads = 0;
  const x = setup(() => { reads++; return pending.promise; });
  const canceled = beginFrameWindow("chat_drag", x.deps);
  canceled.stop(false);
  x.started.resolve(true);
  x.stopped.resolve(timing);
  await tick();
  assert.equal(reads, 0);
  beginFrameWindow("chat_drag", x.deps).stop();
  await tick();
  assert.equal(reads, 1);
  x.consent(null);
  pending.resolve(84_934_656);
  await tick();
  assert.deepEqual(x.reports, []);
});

test("unavailable and invalid RSS still submit valid frame observations without memory properties", async () => {
  for (const read of [async () => null, async () => 0, async () => Infinity, async () => { throw Error("unavailable"); }]) {
    const x = setup(read);
    beginFrameWindow("chat_drag", x.deps).stop();
    x.started.resolve(true);
    x.stopped.resolve(timing);
    await tick();
    assert.deepEqual(x.reports, [[7, "chat_drag", timing]]);
  }
});
test("regrant on the same focused chat permits the next drag without restarting a live stream midway", () => {
  const events: unknown[][] = [];
  const observer = createChatFrameObserver((scenario) => {
    events.push(["start", scenario]);
    return { stop: (report = true) => events.push(["stop", scenario, report]) };
  });
  observer.update({ visible: true, streaming: true, scope: "same-chat" });
  observer.beginDrag();
  observer.cancel(); // revoke
  observer.cancel(); // regrant: no visibility/render/stream transition
  observer.update({ visible: true, streaming: true, scope: "same-chat" });
  assert.deepEqual(events, [
    ["start", "chat_streaming"],
    ["start", "chat_drag_during_stream"],
    ["stop", "chat_drag_during_stream", false],
    ["stop", "chat_streaming", false],
  ]);
  observer.beginDrag();
  observer.momentumEnd();
  assert.deepEqual(events.slice(4), [
    ["start", "chat_drag_during_stream"],
    ["stop", "chat_drag_during_stream", true],
  ]);
  observer.update({ visible: true, streaming: false, scope: "same-chat" });
  observer.update({ visible: true, streaming: true, scope: "same-chat" });
  assert.deepEqual(events.at(-1), ["start", "chat_streaming"]);
  observer.dispose();
});
