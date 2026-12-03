import { expect, it } from "vitest";
import { billingWalletReadinessSchema } from "./billing";
import { billingReadiness, billingWallet } from "@/test/billing-fixture";

it("preserves a ready zero wallet and pending absence as different observations", () => {
  expect(billingWalletReadinessSchema.parse(billingReadiness(billingWallet({ available: "0" }))).wallet?.available).toBe("0");
  expect(billingWalletReadinessSchema.parse(billingReadiness(null)).wallet).toBeNull();
});
it.each([
  ["provisioning", "setup_pending", true, 5],
  ["provisioning", "accounting_not_ready", true, 5],
  ["failed", "provider_unavailable", true, 60],
  ["failed", "setup_failed", false, null],
  ["disabled", "billing_disabled", false, null],
  ["disabled", "provider_not_configured", false, null],
  ["disabled", "rollout_disabled", false, null],
  ["not_eligible", "account_ineligible", false, null],
])("validates %s/%s without manufacturing a wallet", (status, reason, retryable, retry_after_seconds) => {
  expect(billingWalletReadinessSchema.parse({ status, reason, retryable, retry_after_seconds, wallet: null }).wallet).toBeNull();
});
it.each([
  { ...billingReadiness(null), status: "unknown" },
  { ...billingReadiness(null), reason: "unknown" },
  { ...billingReadiness(null), wallet: billingWallet() },
  { ...billingReadiness(), wallet: null },
  { ...billingReadiness(), wallet: billingWallet({ created: true }) },
  { ...billingReadiness(null), retry_after_seconds: null },
  { ...billingReadiness(null), retry_after_seconds: -1 },
  { ...billingReadiness(null), retry_after_seconds: 0.5 },
  { ...billingReadiness(null), status: "disabled", reason: "billing_disabled" },
  { status: "ready" },
  null,
])("rejects inconsistent or unsupported observations %#", observation => {
  expect(billingWalletReadinessSchema.safeParse(observation).success).toBe(false);
});
