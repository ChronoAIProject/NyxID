import assert from "node:assert/strict";
import test from "node:test";
import {
  createMemoryPressureObserver,
  type MemorySignal,
} from "./memoryPressure";
import { deferred } from "../../features/assistant/assistantHookTestHarness";

const settle = () => new Promise<void>((resolve) => setImmediate(resolve));
const warning = {
  signal: "warning",
  source: "ios_uikit",
  app_state: "foreground",
  count: 1,
};
const termination = {
  signal: "termination",
  source: "ios_metrickit_memory_pressure",
  app_state: "background",
  count: 3,
};

test("reads existing counts on foreground and new OS signals after grant on any page", async () => {
  let epoch: number | null = null;
  let wake: (() => void) | undefined;
  const notify = () => wake?.();
  let records: unknown[] = [];
  let reads = 0;
  const sent: MemorySignal[] = [];
  const observer = createMemoryPressureObserver(
    {
      async readMemorySignals() {
        reads++;
        return records.splice(0);
      },
      addListener(name, listener) {
        assert.equal(name, "onMemorySignal");
        wake = listener;
        return {
          remove() {
            wake = undefined;
          },
        };
      },
    },
    "ios",
    () => epoch,
    async (_, row) => {
      sent.push(row);
    },
  );
  observer.update(true);
  assert.equal(reads, 0);
  assert.equal(wake, undefined);
  epoch = 10;
  observer.update(false);
  assert.equal(reads, 0);
  records = [{ ...termination, rawReport: "omit" }];
  observer.update(true);
  await settle();
  records = [
    { ...warning, privatePath: "omit" },
    { ...warning, signal: "termination" },
    { ...termination, app_state: "foreground" },
    { ...warning, source: "android_component_callbacks" },
    { ...warning, count: 0 },
    { ...warning, count: 0.1 },
    { ...warning, source: "unexpected" },
  ];
  notify();
  await settle();
  assert.deepEqual(sent, [termination, warning]);
  observer.update(false);
  assert.equal(wake, undefined);
  observer.dispose();
});

test("waits for in-flight delivery, coalesces wakeups, and drops counts after revocation", async () => {
  const gate = deferred<void>();
  let epoch: number | null = 3;
  let count = 0;
  const probe = {
    signal: "termination",
    source: "android_application_exit_info",
    app_state: "unknown",
    count: 2,
  };
  const sent: MemorySignal[] = [];
  const observer = createMemoryPressureObserver(
    {
      readMemorySignals: async () => {
        count++;
        return [probe, probe];
      },
    },
    "android",
    () => epoch,
    async (_epoch, row) => {
      sent.push(row);
      await gate.promise;
    },
  );
  observer.update(true);
  await settle();
  observer.update(true);
  observer.update(true);
  assert.equal(count, 1);
  assert.deepEqual(sent, [probe]);
  epoch = null;
  observer.update(true);
  gate.resolve();
  await settle();
  assert.equal(count, 1);
  assert.deepEqual(sent, [probe]);
  observer.dispose();
});

test("regrant cannot admit an old OS read and can drain fresh signals", async () => {
  const pending = deferred<unknown>();
  let epoch: number | null = 2;
  let reads = 0;
  const fresh = {
    signal: "warning",
    source: "android_component_callbacks",
    app_state: "unknown",
    count: 2,
  };
  const sent: MemorySignal[] = [];
  const observer = createMemoryPressureObserver(
    {
      readMemorySignals: async () =>
        ++reads === 1 ? pending.promise : [fresh],
    },
    "android",
    () => epoch,
    async (_, row) => {
      sent.push(row);
    },
  );
  observer.update(true);
  epoch = null;
  observer.update(true);
  epoch = 7;
  observer.update(true);
  pending.resolve([{ ...fresh, count: 10 }]);
  await settle();
  assert.deepEqual(sent, [fresh]);
  assert.equal(reads, 2);
  observer.dispose();
});
