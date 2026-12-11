import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import {
  DESKTOP_PREPARING,
  INTERRUPTED_COPY,
  MAX_DESKTOP_RETRIES,
  createDesktopStartup,
  desktopCloseOutcome,
  desktopRetryAllowed,
  desktopStartupSignal,
  useDesktopStartup,
} from "./machine-desktop-startup";

const notice = { type: "starting", code: "node_starting", retry_after_ms: 1_000 };
const startupError = { ...notice, type: "error" };
const abnormalClose = { code: 1006, reason: "" };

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

describe("desktop startup lifecycle", () => {
  it("resumes an ordinary open after losing the network during Starting", () => {
    const setPreparing = vi.fn();
    const startup = createDesktopStartup(false, setPreparing);
    expect(startup.message(notice, false)).toBe(true);
    expect(setPreparing).toHaveBeenLastCalledWith(true);

    const paused = startup.pause();
    expect(paused).toEqual({ retryEarly: false });
    expect(startup.pause()).toBeUndefined();
    startup.resetSocket();
    expect(setPreparing).toHaveBeenLastCalledWith(false);
    expect(startup.retry(false, false, paused!.retryEarly, 0)).toBe("wait");
    expect(startup.resume(false)).toBe("open");
    expect(startup.resume(false)).toBeUndefined();
  });

  it("carries typed startup recovery across network changes using the caller's remaining budget", () => {
    const startup = createDesktopStartup(false, vi.fn());
    const disconnect = vi.fn((_label: string, terminal: boolean, retryEarly: boolean) => {
      startup.resetSocket();
      expect(startup.retry(false, terminal, retryEarly, MAX_DESKTOP_RETRIES - 1)).toBe("schedule");
    });
    expect(startup.message(startupError, false)).toBe(true);
    expect(disconnect).not.toHaveBeenCalled();
    startup.close(abnormalClose, false, disconnect);
    expect(disconnect).toHaveBeenCalledOnce();
    expect(disconnect).toHaveBeenCalledWith(DESKTOP_PREPARING, false, true);

    expect(startup.pause()).toEqual({ retryEarly: true });
    const resumed = startup.resume(false);
    expect(resumed).toEqual({ retryEarly: true });
    if (!resumed || resumed === "open") throw new Error("Expected startup recovery on resume");
    expect(startup.retry(false, false, resumed.retryEarly, MAX_DESKTOP_RETRIES - 1)).toBe("schedule");

    const replacementClose = vi.fn();
    startup.close(abnormalClose, false, replacementClose);
    expect(replacementClose).toHaveBeenCalledWith(INTERRUPTED_COPY, false, false);
    startup.message(notice, false);
    startup.message(notice, false);
    startup.close({ code: 1013, reason: "node_starting" }, false, (_label, terminal, retryEarly) => {
      expect(startup.retry(false, terminal, retryEarly, MAX_DESKTOP_RETRIES)).toBe("stop");
    });
    expect(startup.pause()).toBeUndefined();
  });

  it("ends recovery on a policy close even with a typed error and a network change", () => {
    const startup = createDesktopStartup(false, vi.fn());
    startup.message(startupError, false);
    startup.pause();
    const disconnect = vi.fn((_label: string, terminal: boolean, retryEarly: boolean) => {
      startup.resetSocket();
      expect(startup.retry(false, terminal, retryEarly, 0)).toBe("stop");
    });
    startup.close({ code: 1008, reason: "Denied" }, false, disconnect);
    expect(disconnect).toHaveBeenCalledWith("Denied", true, false);
    expect(startup.resume(false)).toBeUndefined();
  });

  it("clears presentation and starts a fresh lifecycle when the viewer resets", () => {
    const { result } = renderHook(useDesktopStartup);
    const { beginStartup } = result.current;
    let first!: ReturnType<typeof createDesktopStartup>;
    act(() => { first = beginStartup(); });
    act(() => { first.message(notice, false); });
    expect(result.current.preparing).toBe(true);
    act(() => first.connected());
    expect(result.current.preparing).toBe(false);

    act(() => { first.message(notice, false); });
    first.retry(false, false, true, 0);
    first.message(startupError, false);
    expect(result.current.beginStartup).toBe(beginStartup);
    let restarted!: ReturnType<typeof createDesktopStartup>;
    act(() => { restarted = beginStartup(); });
    expect(result.current.preparing).toBe(false);
    const disconnect = vi.fn();
    restarted.close(abnormalClose, false, disconnect);
    expect(disconnect).toHaveBeenCalledWith(INTERRUPTED_COPY, false, false);
    if (!restarted.offline) restarted.pause();
    expect(restarted.resume(false)).toBe("open");
  });
});
