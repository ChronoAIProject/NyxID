import { act, renderHook } from "@testing-library/react";
import { expect, it } from "vitest";
import { parseDesktopInputError } from "@/lib/machine-desktop-input-error";
import { useMachineDesktopPrivacyPause } from "./use-machine-desktop-privacy-pause";

function refusal(reason: string) {
  return parseDesktopInputError({
    event: "input_error",
    input_tool: "type_text",
    input_paused: true,
    reason,
  })!;
}

it("retains uncertainty in its own scope through a stale capacity resume and remount", () => {
  const scope = "uncertain-display";
  const original = renderHook(() => useMachineDesktopPrivacyPause(scope));
  const other = renderHook(() => useMachineDesktopPrivacyPause(scope));
  act(() => {
    expect(original.result.current.record(refusal("redactor_full"), true)).toBe(true);
    expect(original.result.current.request(true)).toBe(true);
    other.result.current.observeDelivery({ kind: "refusal" });
    original.result.current.confirm();
    original.result.current.record(refusal("redactor_full"), true);
  });
  original.unmount();
  other.unmount();

  const remounted = renderHook(() => useMachineDesktopPrivacyPause(scope));
  expect(remounted.result.current.blocked()).toBe(true);
  expect(remounted.result.current.canChangeControl()).toBe(false);
  expect(remounted.result.current.request(false)).toBe(false);
  expect(remounted.result.current.request(true)).toBe(false);
  expect(renderHook(() => useMachineDesktopPrivacyPause("other-display")).result.current.blocked()).toBe(false);
});

it("confirmed delivery leaves the independent capacity pause in the cache", () => {
  const { result } = renderHook(() => useMachineDesktopPrivacyPause("capacity-check"));
  const snapshot = {
    version: 1,
    runtime_id: "runtime-1",
    session_id: "12345678-1234-4234-8234-123456789abc",
    delivery_state: "in_flight",
  } as const;
  act(() => {
    result.current.record(refusal("redactor_full"), true);
    result.current.observeDelivery({ kind: "refusal", snapshot });
  });
  expect(result.current.delivery).toEqual({ kind: "checking", runtimeId: "runtime-1" });
  act(() => {
    result.current.observeDelivery({ kind: "status", snapshot: { ...snapshot, delivery_state: "confirmed" } });
  });
  expect(result.current.delivery).toBeUndefined();
  expect(result.current.pause?.nodePaused).toBe(true);
  expect(result.current.blocked()).toBe(true);
});
