import { expect, it } from "vitest";
import { BILLING_UNITS } from "@/schemas/billing-metrics";
import { formatBillingPrice } from "./billing-price";

it.each([
  ["0.0000046", "4.60"],
  ["0.00000023", "0.23"],
  ["0.000023", "23"],
  ["0.00000008625", "0.08625"],
  ["1", "1,000,000"],
  ["0.000000000001", "0.000001"],
  ["0.0000999", "99.90"],
  ["0.0001001", "100.1"],
  ["999999.999999999999", "999,999,999,999.999999"],
])("quotes %s per token as %s per million", (raw, display) => {
  expect(formatBillingPrice("tokens", raw)).toBe(display + " credits / 1M tokens");
});

it("scales every token class and keeps the underlying admin rate", () => {
  for (const [metric, unit] of Object.entries(BILLING_UNITS)) {
    if (!unit.tokenFamily) continue;
    expect(formatBillingPrice(metric, "0.0000046", "row")).toBe("4.60 credits / 1M tokens");
    expect(formatBillingPrice(metric, "0.000", "row")).toBe("Free");
  }
  expect(formatBillingPrice("input_tokens", "0.0000046")).toBe("Input: 4.60 credits / 1M tokens");
  expect(formatBillingPrice("tokens", "0.000001")).toBe("1 credit / 1M tokens");
  expect(formatBillingPrice("future_tokens", "1")).toBe("1 credits / future_tokens");
  expect(formatBillingPrice("input_tokens", "0.0000046", "admin"))
    .toBe("0.0000046 credits / input token (4.60 credits / 1M tokens)");
});

it.each(["requests", "images", "voice_seconds", "sandbox_disk_gib_seconds", "future_tokens"])(
  "keeps %s in base units",
  (metric) => {
    expect(formatBillingPrice(metric, "0.00000023")).toMatch(/^0\.00000023 credits \/ /);
  },
);
