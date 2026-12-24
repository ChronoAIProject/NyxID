import { beforeEach, describe, expect, it, vi } from "vitest";
import { clearPageviewSession, pageviewSession } from "./web-pageview-session";

const at = 1_800_000_000_000;
const minute = 60_000;
const epoch = "a".repeat(64);

function offer(time: number, binding = epoch, tail = "1") {
  const ms = time.toString(16).padStart(12, "0");
  return {
    epoch: binding,
    token: `${ms.slice(0, 8)}-${ms.slice(8)}-7000-8000-00000000000${tail}.${"7".repeat(64)}`,
  };
}

beforeEach(() => {
  clearPageviewSession();
});

describe("web pageview sessions", () => {
  it("persists across reload and uses server time instead of the browser clock", async () => {
    const first = offer(at);
    expect(pageviewSession(first, "a", "device", 99)).toBe(first.token);
    expect(pageviewSession(offer(at + minute), "a", "device", 100)).toBe(first.token);
    vi.resetModules();
    const { pageviewSession: reloaded } = await import("./web-pageview-session");
    const date = vi.spyOn(Date, "now").mockReturnValue(at - 5 * 24 * 60 * minute);
    try {
      expect(reloaded(offer(at + minute - 30_000), "a", "device", 1)).toBe(first.token);
    } finally {
      date.mockRestore();
    }
  });

  it("rotates at 30 minutes idle, 24 hours total, and on a large backward clock change", () => {
    const first = offer(at);
    expect(pageviewSession(first, "a", "device", 101)).toBe(first.token);
    const afterIdle = offer(at + 30 * minute);
    expect(pageviewSession(afterIdle, "a", "device", 102)).toBe(afterIdle.token);
    for (let index = 1; index <= 49; index++) {
      const fresh = offer(at + (30 + index * 29) * minute);
      expect(pageviewSession(fresh, "a", "device", 102 + index)).toBe(afterIdle.token);
    }
    const afterMax = offer(at + (30 + 24 * 60) * minute);
    expect(pageviewSession(afterMax, "a", "device", 152)).toBe(afterMax.token);
    const earlier = offer(at + 2 * minute);
    expect(pageviewSession(earlier, "a", "device", 153)).toBe(earlier.token);
  });

  it("keeps a session through replica drift and measures rollback from the latest observed time", () => {
    const first = offer(at);
    expect(pageviewSession(first, "a", "device", 160)).toBe(first.token);
    expect(pageviewSession(offer(at + minute), "a", "device", 161)).toBe(first.token);
    expect(pageviewSession(offer(at + minute - 30_000), "a", "device", 162)).toBe(first.token);

    const pastTolerance = offer(at + minute - 30_001);
    expect(pageviewSession(pastTolerance, "a", "device", 163)).toBe(pastTolerance.token);
  });

  it("isolates accounts, login/consent epochs and device permissions", () => {
    expect(pageviewSession(offer(at), "a", "device-a", 201)).toBe(offer(at).token);
    expect(pageviewSession(offer(at + 1), "b", "device-a", 202)).toBe(offer(at + 1).token);
    expect(pageviewSession(offer(at + 2), "b", "device-b", 203)).toBe(offer(at + 2).token);
    const regrant = offer(at + 3, "b".repeat(64));
    expect(pageviewSession(regrant, "b", "device-b", 204)).toBe(regrant.token);
    clearPageviewSession();
    const signIn = offer(at + 4);
    expect(pageviewSession(signIn, "b", "device-b", 205)).toBe(signIn.token);
  });

  it("shares a session across overlapping responses and drops superseded authority", () => {
    const first = offer(at);
    const second = offer(at + 1);
    expect(pageviewSession(second, "a", "device", 302)).toBe(second.token);
    expect(pageviewSession(first, "a", "device", 301)).toBe(second.token);
    expect(pageviewSession(offer(at, "b".repeat(64)), "a", "device", 300)).toBeUndefined();
  });

  it("groups visits in memory when storage is unavailable and denies malformed offers", () => {
    const blocked = vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("blocked"); });
    try {
      expect(pageviewSession(undefined, "a", undefined, 401)).toBeUndefined();
      expect(pageviewSession({ token: "garbage", epoch }, "a", undefined, 401)).toBeUndefined();
      const first = offer(at);
      expect(pageviewSession(first, "a", undefined, 401)).toBe(first.token);
      expect(pageviewSession(offer(at + 1), "a", undefined, 402)).toBe(first.token);
    } finally {
      blocked.mockRestore();
    }
  });
});
