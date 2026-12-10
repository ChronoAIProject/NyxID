import { describe, expect, it } from "vitest";
import {
  DESKTOP_PREPARING,
  MAX_DESKTOP_RETRIES,
  desktopCloseOutcome,
  desktopRetryAllowed,
  desktopStartupSignal,
} from "./machine-desktop-startup";

const notice = { type: "starting", code: "node_starting", retry_after_ms: 1_000 };

describe("desktop startup", () => {
  it("accepts startup messages with bounded hints before the session connects", () => {
    expect(desktopStartupSignal(notice, false)).toBe("starting");
    expect(desktopStartupSignal({ ...notice, type: "error" }, false)).toBe("retry");
    expect(desktopStartupSignal({ code: "node_connection_changed", type: "error" }, false))
      .toBe("retry");
    expect(desktopStartupSignal(notice, true)).toBeUndefined();
    for (const hint of [undefined, -1, 0, 2_001, "1000", 1.5, Infinity]) {
      expect(desktopStartupSignal({ ...notice, retry_after_ms: hint }, false)).toBeUndefined();
    }
  });

  it("prefers policy close and retries only a typed startup failure before connected", () => {
    expect(desktopCloseOutcome({ code: 1006, reason: "" }, false, false).retryEarly).toBe(false);
    expect(desktopCloseOutcome({ code: 1013, reason: "node_offline" }, false, false).retryEarly).toBe(false);
    expect(desktopCloseOutcome({ code: 1013, reason: "node_starting" }, false, true))
      .toEqual({ terminal: false, retryEarly: true, label: DESKTOP_PREPARING });
    expect(desktopCloseOutcome({ code: 1013, reason: "node_connection_changed" }, false, false).retryEarly)
      .toBe(true);
    expect(desktopCloseOutcome({ code: 1008, reason: "Denied" }, false, true))
      .toEqual({ terminal: true, retryEarly: false, label: "Denied" });
  });

  it("uses the existing viewing retry budget for a typed startup close", () => {
    const flags = { established: false, offline: false, retryEarly: true, terminal: false };
    for (let retry = 0; retry < MAX_DESKTOP_RETRIES; retry++) {
      expect(desktopRetryAllowed({ ...flags, retry })).toBe(true);
    }
    expect(desktopRetryAllowed({ ...flags, retry: MAX_DESKTOP_RETRIES })).toBe(false);
    expect(desktopRetryAllowed({ ...flags, terminal: true, retry: 0 })).toBe(false);
    expect(desktopRetryAllowed({ ...flags, retryEarly: false, retry: 0 })).toBe(false);
  });
});
