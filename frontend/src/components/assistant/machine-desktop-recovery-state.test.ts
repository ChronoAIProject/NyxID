import { describe, expect, it } from "vitest";
import {
  controlRefusal,
  readControlWait,
  readDeliverySnapshot,
  reduceDelivery,
  remainingControlSeconds,
} from "./machine-desktop-recovery-state";

const session = "12345678-1234-4234-8234-123456789abc";
const confirmed = {
  version: 1,
  session_id: session,
  runtime_id: "runtime-1",
  delivery_state: "confirmed",
} as const;

describe("desktop recovery metadata", () => {
  it.each([
    { version: 2 },
    { runtime_id: "" },
    { runtime_id: "a".repeat(129) },
    { delivery_state: "unknown" },
    { session_id: "abcd5678-1234-4234-8234-123456789abc" },
  ])("rejects invalid or out of scope snapshots: %j", (patch) => {
    expect(readDeliverySnapshot({ ...confirmed, ...patch }, session)).toBeUndefined();
  });

  it("validates the runtime fence and projects only recognized fields", () => {
    expect(readDeliverySnapshot(confirmed, session, "runtime-2")).toBeUndefined();
    expect(readDeliverySnapshot({ ...confirmed, extra: "ignored" }, session)).toEqual(confirmed);
    expect(readDeliverySnapshot(undefined, session)).toBeUndefined();
  });

  it("uses typed errors without classifying unrelated control limits as uncertainty", () => {
    expect(controlRefusal({ code: "input_delivery_uncertain", error_code: 12426 })).toBe("input_delivery_uncertain");
    expect(controlRefusal({ code: "desktop_control_lease_active", error_code: 12425 })).toBe("desktop_control_lease_active");
    expect(controlRefusal({ error_code: 12407, message: "input_delivery_uncertain" })).toBeUndefined();
  });

  it("bounds the lease duration and calculates remaining time from its receipt", () => {
    expect(readControlWait({ kind: "unavailable" }, 10)).toEqual({ kind: "unavailable" });
    expect(readControlWait({ kind: "none" }, 10)).toEqual({ kind: "none" });
    for (const duration of [-1, Infinity, NaN, "1501", undefined]) {
      expect(readControlWait({ kind: "lease_active", retry_after_ms: duration }, 10)).toBeUndefined();
    }
    expect(readControlWait({ kind: "lease_active", retry_after_ms: 45_000 }, 10)).toEqual({ kind: "lease_active", until: 40_010 });
    expect(readControlWait({ kind: "lease_active", retry_after_ms: 1501 }, 10)).toEqual({ kind: "lease_active", until: 1511 });
    expect(remainingControlSeconds(1511, 510)).toBe(2);
    expect(remainingControlSeconds(1511, 511)).toBe(1);
    expect(remainingControlSeconds(1511, 1511)).toBe(0);
  });
});

describe("desktop delivery recovery", () => {
  it("holds uncertainty until a different runtime is admitted with a known state", () => {
    const hold = reduceDelivery(undefined, {
      kind: "admission",
      snapshot: { ...confirmed, delivery_state: "uncertain" },
    });
    expect(hold).toEqual({ kind: "restart", runtimeId: "runtime-1" });
    expect(reduceDelivery(hold, { kind: "admission", snapshot: confirmed })).toBe(hold);
    const restarted = { ...confirmed, runtime_id: "runtime-2" };
    expect(reduceDelivery(hold, { kind: "status", snapshot: restarted })).toBe(hold);
    expect(reduceDelivery(hold, { kind: "admission", snapshot: restarted })).toBeUndefined();
  });

  it("treats an in-flight refusal as a provisional check and accepts a late uncertainty", () => {
    const snapshot = { ...confirmed, delivery_state: "in_flight" } as const;
    expect(reduceDelivery(undefined, { kind: "status", snapshot })).toBeUndefined();
    const hold = reduceDelivery(undefined, { kind: "refusal", snapshot });
    expect(hold).toEqual({ kind: "checking", runtimeId: "runtime-1" });
    expect(reduceDelivery(hold, { kind: "status", snapshot: confirmed })).toBeUndefined();
    expect(reduceDelivery(hold, { kind: "status", snapshot: { ...confirmed, delivery_state: "uncertain" } })).toEqual({
      kind: "restart",
      runtimeId: confirmed.runtime_id,
    });
  });

  it("preserves a legacy typed refusal without proof of runtime replacement", () => {
    const hold = reduceDelivery(undefined, { kind: "refusal" });
    expect(hold).toEqual({ kind: "restart" });
    expect(reduceDelivery(hold, { kind: "admission", snapshot: confirmed })).toBe(hold);
  });
});
