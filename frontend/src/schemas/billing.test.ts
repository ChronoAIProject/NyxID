import { describe, expect, it } from "vitest";
import {
  BILLING_USAGE_PERIODS,
  billingUsageTotalsSchema,
  billingReadOnlyBlockSchema,
  billingWalletResponseSchema,
  topUpBillingRequestSchema,
  topUpAmountSchema,
  topUpAmountInputSchema,
  DEFAULT_TOP_UP_CREDITS,
  TOP_UP_PRESETS_USD,
  topUpBillingResponseSchema,
  billingUsageResponseSchema,
  billingUsageRowSchema,
  BILLING_SERVICE_FILTER_LIMIT,
  normalizeBillingSearch,
} from "./billing";

describe("billing schemas", () => {
  it("uses Finance's USD budgets for the USD 1 whole-credit wallet", () => {
    expect(DEFAULT_TOP_UP_CREDITS).toBe(20);
    expect(TOP_UP_PRESETS_USD).toEqual([20, 50, 100, 500]);
    for (const amount of [10, 11, 20, 50, 100, 500, 10_000_000]) {
      expect(topUpAmountSchema.safeParse(amount).success, String(amount)).toBe(true);
    }
    for (const amount of [-1, 0, 9, 10.5, 10_000_001, Number.MAX_SAFE_INTEGER, Infinity, NaN]) {
      expect(topUpAmountSchema.safeParse(amount).success, String(amount)).toBe(false);
    }
    // Existing hosted checkouts below the new minimum can still be replayed.
    expect(topUpBillingRequestSchema.safeParse({
      amount_credits: 9, idempotency_key: "legacy-purchase",
    }).success).toBe(true);
  });
  it("validates exact whole-credit text before converting it to a number", () => {
    for (const [input, amount] of [
      ["10", 10], ["20", 20], ["20.0", 20], ["20.0000000000000000", 20],
      ["2e1", 20], ["200e-1", 20], [".020e3", 20], ["20.1e1", 201],
      ["10000000", 10_000_000],
    ] as const) {
      expect(topUpAmountInputSchema.parse(input), input).toBe(amount);
    }
    for (const input of [
      "20.5", "20.0000000000000001", "19.9999999999999999", "9.9999999999999999",
      "10000000.0000000000000001", "2.00000000000000001e1", "1.99999999999999999e1",
    ]) {
      expect(topUpAmountInputSchema.safeParse(input).success, input).toBe(false);
    }
  });

  it("rejects malformed, out-of-range, and non-finite top-up text", () => {
    for (const input of [
      "", "1e", "20.", " 20", "20\n", "+20", "1_000", "1,000", "0x14", "NaN", "Infinity",
      "1e309", "1e-400", "1e9007199254740992", "-20", "0", "9", "10000001",
    ]) {
      expect(topUpAmountInputSchema.safeParse(input).success, JSON.stringify(input)).toBe(false);
    }
  });

  it("preserves the actual optional Machine gateway attribution without creating a second charge", () => {
    const row = billingUsageRowSchema.parse({
      metric: "requests",
      lago_metric_code: "service_requests",
      layer: "platform",
      quantity: 1,
      requests: 1,
      bytes: 0,
      events: 1,
      lago_acked: true,
      estimated_credits: "0.000040",
      machine_usage: {
        node_id: "machine",
        job_id: "job",
        runtime_id: "runtime",
        runtime_generation: null,
        grant_id: null,
        principal_kind: "assistant",
        command: "must not survive safe parsing",
      },
    });
    expect(row.machine_usage).toEqual({
      node_id: "machine",
      job_id: "job",
      runtime_id: "runtime",
      runtime_generation: null,
      grant_id: null,
      principal_kind: "assistant",
    });
    expect(row.estimated_credits).toBe("0.000040");
    expect(row.quantity).toBe(1);
  });

  it("rejects malformed supplied Machine attribution while allowing legacy unattributed rows", () => {
    const row = {
      metric: "requests",
      lago_metric_code: "service_requests",
      layer: "platform",
      quantity: 1,
      requests: 1,
      bytes: 0,
      events: 1,
      lago_acked: true,
    };
    expect(billingUsageRowSchema.safeParse(row).success).toBe(true);
    expect(
      billingUsageRowSchema.safeParse({
        ...row,
        machine_usage: {
          node_id: "machine",
          job_id: "job",
          runtime_id: "runtime",
          runtime_generation: -1,
          grant_id: null,
          principal_kind: "api_key",
        },
      }).success,
    ).toBe(false);
  });
  it("accepts the read-only usage response shape returned by `/billing/usage`", () => {
    const result = billingUsageResponseSchema.safeParse({
      owner_id: "owner-1",
      period: "30d",
      rows: [
        {
          service_slug: "openai",
          service_id: "svc-1",
          metric: "tokens",
          lago_metric_code: "openai.tokens",
          layer: "resale",
          quantity: 42,
          requests: 0,
          bytes: 0,
          events: 2,
          lago_acked: true,
          estimated_credits_micros: 4200,
        },
      ],
      totals: {
        quantity: 42,
        requests: 0,
        bytes: 0,
        events: 2,
        estimated_credits_micros: 4200,
      },
      billing: {
        charging_enabled: false,
        lago_configured: true,
        source: "usage_meter",
        rates_are_approximate: true,
      },
    });

    expect(result.success).toBe(true);
  });

  it("keeps the display contract read-only and approximate", () => {
    expect(
      billingReadOnlyBlockSchema.safeParse({
        charging_enabled: true,
        lago_configured: true,
        source: "lago_wallet",
        rates_are_approximate: false,
      }).success,
    ).toBe(false);
  });

  it("lists only backend-supported usage periods", () => {
    expect(BILLING_USAGE_PERIODS).toEqual(["24h", "7d", "30d", "90d", "all"]);
  });

  it("accepts the wallet response shape returned by `/billing/wallet`", () => {
    const result = billingWalletResponseSchema.safeParse({
      owner_id: "owner-1",
      plan_kind: "prepaid",
      collection_state: "good",
      balance_credits: 100,
      reserved_credits: 10,
      pending_lago_debits: 5,
      pending_topup_expiry_credits: 0,
      available_credits: 85,
      available_with_overdraft_credits: 85,
      has_payment_instrument: false,
      overdraft_cap_credits: 0,
      suspended: false,
      lago_customer_id: "customer-1",
      lago_subscription_id: "subscription-1",
      lago_wallet_id: "wallet-1",
      balance_synced_at: "2026-06-26T00:00:00Z",
      created_at: "2026-06-26T00:00:00Z",
      updated_at: "2026-06-26T00:00:00Z",
      created: false,
    });

    expect(result.success).toBe(true);
  });

  it("requires positive top-up credits and parses checkout responses", () => {
    expect(
      topUpBillingRequestSchema.safeParse({
        amount_credits: 0,
        idempotency_key: "topup-12345678",
      }).success,
    ).toBe(false);

    expect(
      topUpBillingResponseSchema.safeParse({
        owner_id: "owner-1",
        amount_credits: 50,
        idempotency_key: "topup-12345678",
        checkout_url: "https://checkout.example.com/session",
        payment_provider: "stripe",
        lago_wallet_transaction_id: "txn-1",
        lago_invoice_id: "invoice-1",
        status: "checkout_created",
        reused: false,
      }).success,
    ).toBe(true);
  });
});

describe("billing token breakdown", () => {
  it("accepts rows with a token breakdown and defaults cache fields", () => {
    const row = billingUsageRowSchema.parse({
      metric: "tokens",
      lago_metric_code: "platform_tokens",
      layer: "platform",
      quantity: 160,
      requests: 0,
      bytes: 0,
      events: 1,
      lago_acked: true,
      token_breakdown: { prompt_tokens: 120, completion_tokens: 40 },
    });
    expect(row.token_breakdown).toEqual({
      prompt_tokens: 120,
      completion_tokens: 40,
      cached_tokens: 0,
      cache_creation_tokens: 0,
    });
  });

  it("accepts rows without a breakdown", () => {
    const row = billingUsageRowSchema.parse({
      metric: "requests",
      lago_metric_code: "platform_requests",
      layer: "platform",
      quantity: 3,
      requests: 3,
      bytes: 0,
      events: 3,
      lago_acked: true,
    });
    expect(row.token_breakdown).toBeUndefined();
  });
});

describe("billing funding", () => {
  it("preserves zero and exact microcredit funding on rows and totals", () => {
    const funding = {
      wallet_credits_micros: 0,
      grant_credits_micros: 2440,
      allowance_credits_micros: 1200,
      allowance_quantity: 1200,
    };
    const parsed = billingUsageTotalsSchema.parse({
      quantity: 3640,
      requests: 0,
      bytes: 0,
      events: 1,
      estimated_credits_micros: 3640,
      ...funding,
    });
    expect(parsed).toMatchObject(funding);
    expect(
      billingUsageRowSchema.parse({
        ...parsed,
        metric: "tokens",
        lago_metric_code: "tokens",
        layer: "platform",
        lago_acked: true,
      }),
    ).toMatchObject(funding);
    const accepts = (field: string) =>
      billingUsageTotalsSchema.safeParse({ ...parsed, [field]: -1 }).success;
    // A returned charge can exceed the day's use. Allowances have no return.
    expect(accepts("wallet_credits_micros")).toBe(true);
    expect(accepts("grant_credits_micros")).toBe(true);
    expect(accepts("allowance_credits_micros")).toBe(false);
  });
});

describe("normalizeBillingSearch service filter", () => {
  it("migrates the legacy single-service param", () => {
    expect(normalizeBillingSearch({ service: "all" }).services).toEqual([]);
    expect(normalizeBillingSearch({ service: "svc" }).services).toEqual([
      "svc",
    ]);
    expect(
      normalizeBillingSearch({ service: "old", services: ["new"] }).services,
    ).toEqual(["new"]);
  });

  it("dedupes, drops invalid entries and bounds the list", () => {
    expect(
      normalizeBillingSearch({ services: ["a", "a", " ", 7, "b"] }).services,
    ).toEqual(["a", "b"]);
    const many = Array.from({ length: 80 }, (_, index) => `s${index}`);
    expect(normalizeBillingSearch({ services: many }).services).toHaveLength(
      BILLING_SERVICE_FILTER_LIMIT,
    );
    expect(normalizeBillingSearch({ services: "nope" }).services).toEqual([]);
  });

  it("accepts only the topup action", () => {
    expect(normalizeBillingSearch({ action: "topup" }).action).toBe("topup");
    expect(normalizeBillingSearch({ action: "refund" }).action).toBeUndefined();
  });
});

describe("bill contracts", () => {
  it("preserves exact tax strings and rejects numeric money", async () => {
    const { currentBillSchema, usageInvoicesSchema } =
      await import("./billing");
    const { currentBill, usageInvoices } =
      await import("@/test/billing-bill-fixture");
    expect(currentBillSchema.parse(currentBill).tax_total).toBe("0.91");
    expect(
      usageInvoicesSchema.parse(usageInvoices).invoices[0]
        ?.prepaid_credits_applied,
    ).toBe("10.9");
    expect(
      currentBillSchema.safeParse({ ...currentBill, tax_total: 0.91 }).success,
    ).toBe(false);
  });
});

describe("billing profile and SGD contracts", () => {
  it("accepts a non-GST company and nullable clears, refusing tax-control fields", async () => {
    const { billingProfileUpdateSchema } = await import("./billing");
    const company = { customer_type: "company", legal_name: "Acme", registration_number: "202412345A", tax_id: null, address: null };
    expect(billingProfileUpdateSchema.parse(company)).toEqual(company);
    expect(billingProfileUpdateSchema.safeParse({ ...company, legal_name: " " }).success).toBe(false);
    expect(billingProfileUpdateSchema.safeParse({ ...company, tax_codes: ["overseas_zero"] }).success).toBe(false);
    expect(billingProfileUpdateSchema.safeParse({ ...company, address: { line1: null, line2: null, city: null, state: null, postal_code: null, country: "sg" } }).success).toBe(false);
  });
  it("parses the single empty profile status and preserves version names", async () => {
    const { billingProfileSchema, billingProfileIsSynced } = await import("./billing");
    const profile = { owner_id: "11111111-1111-4111-8111-111111111111", version: 0, customer_type: "individual", legal_name: null, registration_number: null, tax_id: null, address: null, source: "user_profile", updated_at: null, lago_sync_status: "not_provisioned", lago_synced_version: 0, lago_synced_at: null };
    expect(billingProfileSchema.parse(profile)).toEqual(profile);
    expect(billingProfileIsSynced(billingProfileSchema.parse({ ...profile, version: 2, lago_sync_status: "synced", lago_synced_version: 1 }))).toBe(false);
    expect(billingProfileSchema.safeParse({ ...profile, lago_sync_status: "not_saved" }).success).toBe(false);
  });
  it("keeps historical invoices compatible and parses signed SGD rounding adjustments", async () => {
    const { usageInvoiceSchema } = await import("./billing");
    const { usageInvoices } = await import("@/test/billing-bill-fixture");
    expect(usageInvoiceSchema.parse(usageInvoices.invoices[0]).sgd_equivalent).toBeUndefined();
    const equivalent = { currency: "SGD", fx_rate_id: "rate-1", fx_rate: "1.345", fx_effective_date: "2026-09-30", fx_source: "MAS", rounding_mode: "half_up_per_line", subtotal_cents: "1345", tax_cents: "122", rounding_adjustment_cents: "-1", total_cents: "1466", prepaid_credits_applied_cents: "1000", amount_due_cents: "466" };
    expect(usageInvoiceSchema.parse({ ...usageInvoices.invoices[0], sgd_equivalent: equivalent }).sgd_equivalent).toEqual(equivalent);
  });
});

it("requires bounded canonical integer strings for every SGD monetary field", async () => {
  const { sgdInvoiceEquivalentSchema } = await import("./billing");
  const equivalent = { currency: "SGD", fx_rate_id: "rate-1", fx_rate: "1.345", fx_effective_date: "2026-09-30", fx_source: "MAS", rounding_mode: "half_up_per_line", subtotal_cents: "1345", tax_cents: "122", rounding_adjustment_cents: "-1", total_cents: "1466", prepaid_credits_applied_cents: "1000", amount_due_cents: "466" };
  for (const key of ["subtotal_cents", "tax_cents", "total_cents", "prepaid_credits_applied_cents", "amount_due_cents", "rounding_adjustment_cents"] as const) {
    for (const invalid of [1345, "01", "-0", "+1", "1e3", "1.0", " 1", "1 ", "", "99999999999999999999"]) {
      expect(sgdInvoiceEquivalentSchema.safeParse({ ...equivalent, [key]: invalid }).success, `${key}: ${invalid}`).toBe(false);
    }
    if (key !== "rounding_adjustment_cents") expect(sgdInvoiceEquivalentSchema.safeParse({ ...equivalent, [key]: "-1" }).success).toBe(false);
  }
  expect(sgdInvoiceEquivalentSchema.parse({ ...equivalent, total_cents: "9223372036854775807" }).total_cents).toBe("9223372036854775807");
  expect(sgdInvoiceEquivalentSchema.safeParse({ ...equivalent, total_cents: "9223372036854775808" }).success).toBe(false);
});


it("requires a positive exact FX rate with no more than twelve fractional digits", async () => {
  const { sgdInvoiceEquivalentSchema } = await import("./billing");
  const equivalent = { currency: "SGD", fx_rate_id: "rate-1", fx_rate: "1.345", fx_effective_date: "2026-09-30", fx_source: "MAS", rounding_mode: "half_up_per_line", subtotal_cents: "1345", tax_cents: "122", rounding_adjustment_cents: "-1", total_cents: "1466", prepaid_credits_applied_cents: "1000", amount_due_cents: "466" };
  for (const fx_rate of ["1.345", "0.000000000001", "1.123456789012"]) expect(sgdInvoiceEquivalentSchema.parse({ ...equivalent, fx_rate }).fx_rate).toBe(fx_rate);
  for (const fx_rate of ["0", "0.000000000000", "-1", "-0.1", "1.1234567890123", 1.345]) expect(sgdInvoiceEquivalentSchema.safeParse({ ...equivalent, fx_rate }).success, String(fx_rate)).toBe(false);
});


describe("billing profile Unicode scalar limits", () => {
  const company = { customer_type: "company", legal_name: "Acme", registration_number: null, tax_id: null, address: { line1: null, line2: null, city: null, state: null, postal_code: null, country: "SG" } };
  const metadata = { owner_id: "11111111-1111-4111-8111-111111111111", version: 1, source: "user_profile", updated_at: null, lago_sync_status: "synced", lago_synced_version: 1, lago_synced_at: null };
  it.each([
    ["legal_name", 200], ["registration_number", 64], ["tax_id", 64],
    ["line1", 200], ["line2", 200], ["city", 100], ["state", 100], ["postal_code", 32],
  ] as const)("accepts %s at %s scalars and refuses an extra scalar on both wire directions", async (field, maximum) => {
    const { billingProfileUpdateSchema, billingProfileSchema } = await import("./billing");
    const payload = (text: string) => ["legal_name", "registration_number", "tax_id"].includes(field)
      ? { ...company, [field]: text }
      : { ...company, address: { ...company.address, [field]: text } };
    for (const value of ["\u{1F680}".repeat(maximum), "A".repeat(maximum - 1) + "\u{1F680}"]) {
      expect(Array.from(value)).toHaveLength(maximum);
      expect(billingProfileUpdateSchema.parse(payload(value))).toEqual(payload(value));
      expect(billingProfileSchema.parse({ ...payload(value), ...metadata })).toEqual({ ...payload(value), ...metadata });
    }
    for (const value of ["\u{1F680}".repeat(maximum + 1), "A".repeat(maximum + 1)]) {
      expect(billingProfileUpdateSchema.safeParse(payload(value)).success).toBe(false);
      expect(billingProfileSchema.safeParse({ ...payload(value), ...metadata }).success).toBe(false);
    }
  });
  it("round-trips the reported 150 supplementary-character legal name through JSON and profile DTOs", async () => {
    const { billingProfileUpdateSchema, billingProfileSchema } = await import("./billing");
    const legal_name = "\u{1F680}".repeat(150);
    expect(legal_name.length).toBe(300);
    const update = billingProfileUpdateSchema.parse({ ...company, legal_name });
    const readback = billingProfileSchema.parse(JSON.parse(JSON.stringify({ ...update, ...metadata })));
    const { customer_type, registration_number, tax_id, address } = readback;
    expect(billingProfileUpdateSchema.parse({ customer_type, legal_name: readback.legal_name, registration_number, tax_id, address })).toEqual(update);
    expect(billingProfileUpdateSchema.safeParse({ ...update, address: { ...company.address, country: "\u{1F680}" } }).success).toBe(false);
  });
});
