import { afterEach, expect, it, vi } from "vitest";
import { scheduleDeadline } from "./schedule-deadline";

afterEach(() => { vi.useRealTimers(); });

it("wakes once at expiry even when the first wake reads the same time", () => {
  vi.useFakeTimers();
  const start = Date.now();
  const update = vi.fn();
  scheduleDeadline(start + 1, update);
  vi.setSystemTime(start - 1);
  vi.advanceTimersByTime(1);
  expect(update).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1);
  expect(update).toHaveBeenCalledExactlyOnceWith(start + 1);
  expect(vi.getTimerCount()).toBe(0);
});

it("cancels the replacement timer for a distant deadline", () => {
  vi.useFakeTimers();
  const update = vi.fn();
  const cancel = scheduleDeadline(Date.now() + 2_147_483_648, update);
  vi.advanceTimersByTime(2_147_483_647);
  expect(update).not.toHaveBeenCalled();
  expect(vi.getTimerCount()).toBe(1);
  cancel();
  expect(vi.getTimerCount()).toBe(0);
});

it("stops periodic updates at the deadline", () => {
  vi.useFakeTimers();
  const start = Date.now();
  const update = vi.fn();
  scheduleDeadline(start + 1500, update, 1000);
  vi.advanceTimersByTime(3000);
  expect(update.mock.calls).toEqual([[start + 1000], [start + 1500]]);
  expect(vi.getTimerCount()).toBe(0);
});
