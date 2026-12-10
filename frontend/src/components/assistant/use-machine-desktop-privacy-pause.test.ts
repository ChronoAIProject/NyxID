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
    expect(other.result.current.record(refusal("input_delivery_uncertain"), false)).toBe(true);
    original.result.current.confirm();
    original.result.current.record(refusal("redactor_full"), true);
  });
  original.unmount();
  other.unmount();

  const remounted = renderHook(() => useMachineDesktopPrivacyPause(scope));
  expect(remounted.result.current.blocked()).toBe(true);
  expect(remounted.result.current.canHandBack()).toBe(false);
  expect(remounted.result.current.request(false)).toBe(false);
  expect(remounted.result.current.request(true)).toBe(false);
  expect(renderHook(() => useMachineDesktopPrivacyPause("other-display")).result.current.blocked()).toBe(false);
});
