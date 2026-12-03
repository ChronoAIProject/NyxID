import { describe, expect, it } from "vitest";
import { ApiError } from "@/lib/api-client";
import { templateFailure } from "./skillset-requests";
describe("typed template failures", () => {
  it.each([
    [403, "forbidden", "ornn_principal_denied", "access"],
    [400, "validation_error", "pinned_version_mismatch", "mismatch"],
    [409, "conflict", "skillset_different_pin", "different"],
    [409, "conflict", "skillset_capacity_full", "full"],
    [409, "conflict", "skills_revision_conflict", "revision"],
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
