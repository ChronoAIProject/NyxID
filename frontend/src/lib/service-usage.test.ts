import { describe, expect, it } from "vitest";
import { billingUsage } from "@/test/billing-fixture";
import { billingUsageResponseSchema, type BillingUsageRow } from "@/schemas/billing";
import {
  serviceUsageDaily,
  serviceUsageSummary,
  serviceUsageTrend,
} from "./service-usage";

const row = (overrides: Partial<BillingUsageRow>): BillingUsageRow => ({
  service_slug: "llm-deepseek",
  metric: "tokens",
  lago_metric_code: "platform_svc_llm-deepseek_pk",
  layer: "platform",
  quantity: 0,
  requests: 0,
  bytes: 0,
  events: 0,
  lago_acked: true,
  billable: true,
  ...overrides,
  detail_retained: overrides.detail_retained ?? true,
});

describe("serviceUsageSummary", () => {
  it("keeps a UTC return day and nets both days by service and funding source", () => {
    const metric = "sandbox_cpu_millis_seconds";
    const usage = (day: string, credits: number) => row({
      service_slug: "sandbox", metric, day, events: 1, quantity: credits * 100,
      estimated_credits_micros: credits * 1_000_000,
      wallet_credits_micros: credits * 600_000,
      grant_credits_micros: credits * 400_000,
    });
    const charge = usage("2026-01-02T00:00:00Z", 10);
    const correction = usage("2026-01-03T00:00:00Z", -2);
    const oneDay = billingUsageResponseSchema.parse(billingUsage([correction]));
    expect(oneDay.totals).toMatchObject({ quantity: -200, wallet_credits_micros: -1_200_000 });
    const { rows } = billingUsageResponseSchema.parse(billingUsage([charge, correction]));
    const days = serviceUsageDaily(rows, "sandbox", "7d", new Date(correction.day!));
    expect(days?.at(-1)).toMatchObject({
      quantities: [{ metric, quantity: -200 }], charged: "-2", wallet: "-1.2", grant: "-0.8",
    });
    expect(serviceUsageSummary(rows, "sandbox")).toMatchObject({
      quantities: [{ metric, quantity: 800 }], charged: "8", wallet: "4.8", grant: "3.2",
    });
  });

  it("marks provisional funding in the period and the affected day", () => {
    const day = "2026-01-03T00:00:00Z";
    const rows = [row({ day, funding_pending: true, estimated_credits: "1", wallet_credits: "1" })];
    const pending = { charged: null, fundingPending: true };
    expect(serviceUsageSummary(rows, "llm-deepseek")).toMatchObject(pending);
    const days = serviceUsageDaily(rows, "llm-deepseek", "7d", new Date(day));
    expect(days?.at(-1)).toMatchObject(pending);
    expect(days?.at(-2)?.fundingPending).toBe(false);
  });

  it("counts token-metered calls from events and splits funding", () => {
    const summary = serviceUsageSummary(
      [
        row({
          quantity: 300,
          events: 2,
          api_key_id: "k1",
          api_key_name: "heca",
          estimated_credits: "0.0003",
          grant_credits: "0.0003",
        }),
        row({
          quantity: 210,
          events: 1,
          estimated_credits: "0.00021",
          wallet_credits: "0.00021",
        }),
        row({ service_slug: "other", quantity: 99, events: 9 }),
      ],
      "llm-deepseek",
    );
    expect(summary).toMatchObject({
      calls: 3,
      quantities: [{ metric: "tokens", quantity: 510 }],
      charged: "0.00051",
      grant: "0.0003",
      wallet: "0.00021",
      allowance: "0",
      billable: true,
      agents: [
        { name: "heca", calls: 2 },
        { name: null, calls: 1 },
      ],
    });
  });

  it("counts raw and permanent rollup rows together for a 90-day service total", () => {
    const summary = serviceUsageSummary(
      [row({ events: 2, detail_retained: true, api_key_id: "k1", api_key_name: "Current agent" }), row({ events: 3, detail_retained: false })],
      "llm-deepseek",
    );
    expect(summary?.calls).toBe(5);
    expect(summary?.agents).toEqual([{ name: "Current agent", calls: 2 }]);
  });

  it("reports metering-only usage without a charge and unsettled charges as unknown", () => {
    expect(
      serviceUsageSummary(
        [row({ billable: false, metric: "requests", quantity: 4, events: 4 })],
        "llm-deepseek",
      ),
    ).toMatchObject({ calls: 4, billable: false, charged: "0" });
    expect(
      serviceUsageSummary([row({ events: 1 })], "llm-deepseek")?.charged,
    ).toBeNull();
    expect(serviceUsageSummary([row({})], "api-twitter")).toBeNull();
  });
});

describe("serviceUsageDaily", () => {
  const now = new Date("2026-10-06T12:00:00Z");
  it("zero-fills each UTC day of the period, oldest first", () => {
    const series = serviceUsageDaily(
      [
        row({
          day: "2026-10-04T00:00:00Z",
          events: 2,
          quantity: 20,
          estimated_credits: "0.1",
        }),
        row({
          day: "2026-10-06T00:00:00Z",
          events: 1,
          quantity: 5,
          estimated_credits: "0.05",
        }),
      ],
      "llm-deepseek",
      "7d",
      now,
    );
    expect(series?.map((d) => [d.day, d.calls, d.charged])).toEqual([
      ["2026-09-30", 0, "0"],
      ["2026-10-01", 0, "0"],
      ["2026-10-02", 0, "0"],
      ["2026-10-03", 0, "0"],
      ["2026-10-04", 2, "0.1"],
      ["2026-10-05", 0, "0"],
      ["2026-10-06", 1, "0.05"],
    ]);
  });

  it("has no daily view for 24h or a server without day buckets", () => {
    expect(serviceUsageDaily([], "llm-deepseek", "24h", now)).toBeNull();
    expect(
      serviceUsageDaily([row({ events: 1 })], "llm-deepseek", "30d", now),
    ).toBeNull();
    expect(
      serviceUsageDaily(
        [row({ service_slug: "other" })],
        "llm-deepseek",
        "30d",
        now,
      ),
    ).toBeNull();
    expect(serviceUsageDaily([], "llm-deepseek", "30d", now)).toHaveLength(30);
  });
});

describe("serviceUsageSummary models", () => {
  it("ranks named models by calls and skips unnamed rows", () => {
    const summary = serviceUsageSummary(
      [
        row({ model: "deepseek-chat", events: 2 }),
        row({ model: "deepseek-reasoner", events: 5 }),
        row({ model: "deepseek-chat", events: 1 }),
        row({ events: 4 }),
      ],
      "llm-deepseek",
    );
    expect(summary?.models).toEqual([
      { name: "deepseek-reasoner", calls: 5 },
      { name: "deepseek-chat", calls: 3 },
    ]);
  });
});

describe("serviceUsageTrend", () => {
  it("differences nested period totals into per-day windows", () => {
    const calls = (events: number) => [row({ events })];
    const trend = serviceUsageTrend(
      { "24h": calls(2), "7d": calls(8), "30d": calls(31), "90d": [...calls(31), row({ events: 120, detail_retained: false })] },
      "llm-deepseek",
    );
    expect(
      trend.map(({ label, calls, perDay }) => [label, calls, perDay]),
    ).toEqual([
      ["30–90 days ago", 120, 2],
      ["7–30 days ago", 23, 1],
      ["1–7 days ago", 6, 1],
      ["Last 24 hours", 2, 2],
    ]);
  });

  it("never reports a negative window when periods race", () => {
    const trend = serviceUsageTrend(
      {
        "24h": [row({ events: 3 })],
        "7d": [row({ events: 2 })],
        "30d": [],
        "90d": [],
      },
      "llm-deepseek",
    );
    expect(trend.every((slot) => slot.calls >= 0)).toBe(true);
  });
});
