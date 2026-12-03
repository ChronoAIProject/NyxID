import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiError } from "@/lib/api-client";
import { assistantJson } from "./assistant-http";
vi.mock("./assistant-http", () => ({ assistantJson: vi.fn() }));
import { templateFailure, templateRequest } from "./skillset-requests";
describe("typed template failures", () => {
  it.each([
    [403, "forbidden", "ornn_principal_denied", "access"],
    [400, "validation_error", "pinned_version_mismatch", "mismatch"],
    [409, "conflict", "skillset_different_pin", "different"],
    [409, "conflict", "skillset_capacity_full", "full"],
    [409, "conflict", "skills_revision_conflict", "revision"],
    [409, "conflict", "template_catalog_changed", "catalog"],
    [503, "security_readiness_unavailable", undefined, "unavailable"],
    [404, "not_found", undefined, "retry"],
    [409, "conflict", undefined, "retry"],
  ])("classifies %s %s %s explicitly", (status, error, reason, expected) => {
    expect(templateFailure(new ApiError(status as number, { error: error as string, error_code: 1004, message: "Fixture", details: reason ? { reason } : undefined }))).toBe(expected);
  });
  it("recognizes timeout separately", () => { expect(templateFailure(new DOMException("Expired", "TimeoutError"))).toBe("timeout"); });
  it("preserves generic conflict recovery only for the supported legacy skill Start", () => {
    const error = new ApiError(409, { error: "conflict", error_code: 1004, message: "Fixture" });
    expect(templateFailure(error, "skill")).toBe("legacy");
    expect(templateFailure(error, "skillset")).toBe("retry");
    expect(templateFailure(new ApiError(404, { error: "not_found", error_code: 1004, message: "Fixture" }), "skill")).toBe("retry");
  });
});

describe("template request deadlines", () => {
  afterEach(() => vi.useRealTimers());
  it.each([["overview", 25_000], ["Start", 35_000]] as const)("bounds %s at %sms including body reads", async (_label, budget) => {
    vi.useFakeTimers();
    vi.mocked(assistantJson).mockImplementation(async (_endpoint, options) => new Promise<never>((_resolve, reject) => {
      options?.signal?.addEventListener("abort", () => reject(options.signal!.reason), { once: true });
    }));
    const controller = new AbortController();
    const request = templateRequest("/fixture", controller, () => undefined, {}, budget);
    const rejected = expect(request).rejects.toMatchObject({ name: "TimeoutError" });
    await vi.advanceTimersByTimeAsync(budget - 1);
    expect(controller.signal.aborted).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    await rejected;
    expect(controller.signal.aborted).toBe(true);
  });
});
