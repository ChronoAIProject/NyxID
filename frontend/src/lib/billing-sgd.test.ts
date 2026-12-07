import { describe, expect, it } from "vitest";
import { formatSgdCents } from "./billing-sgd";

describe("exact SGD cents", () => {
  it.each([
    ["9007199254740991", "SGD 90,071,992,547,409.91"],
    ["9223372036854775807", "SGD 92,233,720,368,547,758.07"],
    ["-1", "-SGD 0.01"],
    ["0", "SGD 0.00"],
  ])("formats %s without losing a cent", (cents, expected) => {
    expect(formatSgdCents(cents, "en-US").replaceAll("\u00a0", " ")).toBe(expected);
  });
  it("retains locale grouping, decimal separator and currency placement", () => {
    expect(formatSgdCents("9007199254740991", "de-DE")).toBe("90.071.992.547.409,91\u00a0SGD");
    expect(formatSgdCents("-1", "de-DE")).toBe("-0,01\u00a0SGD");
  });
});
