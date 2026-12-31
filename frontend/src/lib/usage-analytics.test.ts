import { expect, it } from "vitest";
import {
  ANALYTICS_BATCH_MAX_PANELS,
  analyticsBatchPath,
  analyticsPanelSpecKey,
  analyticsPath,
  buildAnalyticsBatchPlan,
  EMPTY_FILTERS,
  filterError,
  formatAnalyticsValue,
  newPanel,
  newView,
  summaryPanelSpec,
  TEMPLATE_COPY,
  duplicatePanel,
  panelSpan,
  partialBucket,
  bucketBounds,
  timeBucketStart,
} from "./usage-analytics";
import {
  SAMPLE_OPTIONS,
  sampleAnalytics,
} from "@/components/billing-analytics/sample-data";
import {
  analyticsPanelSchema,
  analyticsResponseSchema,
  workspaceConfigSchema,
} from "@/schemas/usage-analytics";

it("preserves old panel widths and validates persisted sizing", () => {
  expect(panelSpan(newPanel())).toBe(1);
  expect(panelSpan(newPanel({ wide: true }))).toBe(3);
  expect(panelSpan(newPanel({ wide: true, span: 2 }))).toBe(2);
  expect(
    analyticsPanelSchema.safeParse({ ...newPanel(), span: 4 }).success,
  ).toBe(false);
});

it("accepts twenty chart series plus Other", () => {
  const panel = newPanel({ top: 20 });
  expect(analyticsPanelSchema.safeParse(panel).success).toBe(true);
  const result = sampleAnalytics(EMPTY_FILTERS, panel);
  expect(analyticsResponseSchema.safeParse(result).success).toBe(true);
  expect(
    analyticsResponseSchema.safeParse({
      ...result,
      series: Array.from({ length: 21 }, () => result.series[0]),
    }).success,
  ).toBe(true);
});

it("checks count units on chart totals, points, series and slices independently", () => {
  const data = sampleAnalytics(EMPTY_FILTERS, newPanel({ top: 5 }));
  const points = [{ ...data.points[0]!, value: -1 }];
  const series = [{ ...data.series[0]!, points }];
  const slices = [{ ...data.slices[0]!, value: -1 }];
  const counts = {
    ...data,
    unit: "requests",
    total: 0,
    points: [{ ...data.points[0]!, value: null }],
  };
  expect(analyticsResponseSchema.safeParse(counts).success).toBe(true);
  for (const invalid of [
    { unit: "requests", total: -1 },
    { unit: "events", points },
    { unit: "tokens", series },
    { unit: "unknown_cost_events", slices },
  ]) {
    expect(
      analyticsResponseSchema.safeParse({ ...data, ...invalid }).success,
    ).toBe(false);
  }
  for (const unit of [
    "sandbox_disk_gib_seconds",
    "microcredits",
    "future_tokens",
  ]) {
    const result = { ...data, unit, total: -1, points, series, slices };
    expect(analyticsResponseSchema.safeParse(result).success).toBe(true);
  }
});

it("aligns calendar intervals in UTC and marks clipped edge buckets", () => {
  expect(
    new Date(
      timeBucketStart(Date.parse("2024-03-03T23:59:59Z"), "week"),
    ).toISOString(),
  ).toBe("2024-02-26T00:00:00.000Z");
  expect(
    new Date(bucketBounds("2024-02-01T00:00:00Z", "month").end).toISOString(),
  ).toBe("2024-03-01T00:00:00.000Z");
  const data = sampleAnalytics(EMPTY_FILTERS, newPanel({ interval: "week" }));
  expect(partialBucket(data.points[0]!.bucket, data)).toBe(true);
});

it("keeps totals and provider token classes consistent across intervals", () => {
  const baseline = sampleAnalytics(EMPTY_FILTERS, newPanel());
  for (const interval of ["hour", "day", "week", "month"] as const) {
    const cost = sampleAnalytics(EMPTY_FILTERS, newPanel({ interval }));
    expect(cost.total).toBe(baseline.total);
    expect(cost.points.reduce((sum, point) => sum + point.value!, 0)).toBe(
      cost.total,
    );
    const input = sampleAnalytics(
      EMPTY_FILTERS,
      newPanel({ interval, measure: "prompt_tokens" }),
    );
    const output = sampleAnalytics(
      EMPTY_FILTERS,
      newPanel({ interval, measure: "completion_tokens" }),
    );
    const total = sampleAnalytics(
      EMPTY_FILTERS,
      newPanel({ interval, measure: "total_tokens" }),
    );
    expect(input.unit).toBe("tokens");
    expect(input.total! + output.total!).toBe(total.total);
    for (let i = 0; i < total.points.length; i++)
      expect(input.points[i]!.value! + output.points[i]!.value!).toBe(
        total.points[i]!.value,
      );
    expect(analyticsPath(EMPTY_FILTERS, newPanel({ interval }))).toContain(
      `interval=${interval}`,
    );
  }
});

it("starts with Operations and persists large boards without a panel count limit", () => {
  const view = newView();
  expect(view.layout).toBe("operations");
  expect(TEMPLATE_COPY.operations.recommended).toBe(true);
  expect(TEMPLATE_COPY.overview.recommended).toBe(false);
  expect(TEMPLATE_COPY.explorer.recommended).toBe(false);
  expect(view.panels).toHaveLength(8);
  expect(view.panels.map((panel) => panel.measure)).toContain(
    "audio_output_tokens",
  );
  view.panels = Array.from({ length: 1000 }, () => newPanel());
  const config = { version: 1, draft: view, saved_views: [] };
  expect(workspaceConfigSchema.safeParse(config).success).toBe(true);
  const tooLarge = workspaceConfigSchema.safeParse({
    ...config,
    saved_views: Array.from({ length: 10 }, () => ({
      ...view,
      id: crypto.randomUUID(),
    })),
  });
  expect(tooLarge.success).toBe(false);
  if (!tooLarge.success)
    expect(tooLarge.error.issues[0]?.message).toContain("1 MiB");
});

it("duplicates Unicode panel titles within the persisted byte limit", () => {
  const original = newPanel({ title: "計".repeat(33) });
  const copy = duplicatePanel(original);
  expect(copy.id).not.toBe(original.id);
  expect(copy.title).toMatch(/ copy$/);
  expect(analyticsPanelSchema.safeParse(copy).success).toBe(true);
});

it("keeps filter keys canonical and separates actors from billing owners", () => {
  const panel = newPanel();
  const one = analyticsPath(
    {
      ...EMPTY_FILTERS,
      services: ["b", "a"],
      actors: ["actor"],
      owners: ["org"],
    },
    panel,
  );
  const two = analyticsPath(
    {
      ...EMPTY_FILTERS,
      services: ["a", "b", "a"],
      actors: ["actor"],
      owners: ["org"],
    },
    panel,
  );
  expect(one).toBe(two);
  expect(one).toContain("actors=actor&owners=org");
});
it("validates custom bounds and never turns missing cost into zero", () => {
  expect(filterError({ ...EMPTY_FILTERS, period: "custom" })).toBeTruthy();
  expect(
    filterError({
      ...EMPTY_FILTERS,
      period: "custom",
      from: "2026-01-01T00:00:00Z",
      to: "2026-02-02T00:00:00Z",
    }),
  ).toBeTruthy();
  expect(formatAnalyticsValue(null, "microcredits")).toBe("Unknown");
  expect(formatAnalyticsValue(1, "microcredits")).toBe("0.000001");
});
it("uses complete sample populations for Top 5/10, time series, and aggregate", () => {
  for (const top of [0, 5, 10] as const) {
    const data = analyticsResponseSchema.parse(
      sampleAnalytics(EMPTY_FILTERS, newPanel({ top })),
    );
    expect(data.slices.reduce((sum, slice) => sum + slice.value!, 0)).toBe(
      data.total,
    );
    expect(data.points.reduce((sum, point) => sum + point.value!, 0)).toBe(
      data.total,
    );
    expect(data.slices.length).toBe(top === 0 ? 1 : top + 1);
  }
});
it("filters sample services, organizations, and users rather than relabeling unchanged data", () => {
  const panel = newPanel({ measure: "quantity", metric: "images" });
  const all = sampleAnalytics(EMPTY_FILTERS, panel);
  const openai = sampleAnalytics(
    { ...EMPTY_FILTERS, services: [SAMPLE_OPTIONS.services[0]!.id] },
    panel,
  );
  expect(all.total).toBeGreaterThan(0);
  expect(openai.total).toBe(0);
  const person = sampleAnalytics(
    { ...EMPTY_FILTERS, actors: [SAMPLE_OPTIONS.actors[0]!.id] },
    newPanel({ measure: "requests" }),
  );
  expect(person.totals.unique_users).toBe(1);
  const org = sampleAnalytics(
    { ...EMPTY_FILTERS, owners: [SAMPLE_OPTIONS.owners[0]!.id] },
    newPanel(),
  );
  expect(org.total).toBeLessThan(
    sampleAnalytics(EMPTY_FILTERS, newPanel()).total!,
  );
});

it("supports model breakdowns in persisted views and conserves their token totals", () => {
  const panel = newView().panels.find((item) => item.title === "Tokens by model")!;
  expect(panel.breakdown).toBe("model");
  expect(panel.measure).toBe("total_tokens");
  expect(analyticsPanelSchema.parse(panel).breakdown).toBe("model");
  expect(analyticsPath(EMPTY_FILTERS, panel)).toContain("breakdown=model");
  const filters = {
    ...EMPTY_FILTERS,
    services: [SAMPLE_OPTIONS.services[0]!.id],
  };
  const models = sampleAnalytics(filters, panel);
  expect(models.slices).toHaveLength(2);
  expect(
    models.slices.every((slice) => slice.label.startsWith("sample-model-1-")),
  ).toBe(true);
  expect(models.slices.reduce((sum, slice) => sum + slice.value!, 0)).toBe(
    models.total,
  );
  expect(models.total).toBe(
    sampleAnalytics(filters, { ...panel, breakdown: "service" }).total,
  );
});

it("deduplicates, canonically orders, and chunks batch panel specs across the cap", () => {
  const view = newView("operations");
  const summary = summaryPanelSpec(view);
  expect(analyticsPanelSpecKey(summary)).toBe("cost:tokens:service:5");

  const plan = buildAnalyticsBatchPlan([summary, ...view.panels]);
  // Default Operations has 8 panels + Summary, where Cost & traffic, Service
  // spend, and Summary all share cost:tokens:service:5 -> 7 unique specs in 1 chunk.
  expect(plan.chunks).toHaveLength(1);
  expect(plan.chunks[0]).toHaveLength(7);

  // Reordering panels produces the exact same batch URL (no cache bust).
  const reversed = buildAnalyticsBatchPlan([
    summary,
    ...[...view.panels].reverse(),
  ]);
  expect(analyticsBatchPath(EMPTY_FILTERS, plan.chunks[0]!)).toBe(
    analyticsBatchPath(EMPTY_FILTERS, reversed.chunks[0]!),
  );

  // Exceeding the cap splits cleanly while grouping intervals together.
  const many = [
    ...Array.from({ length: ANALYTICS_BATCH_MAX_PANELS }, (_, i) =>
      newPanel({
        measure: i < 6 ? "cost" : "requests",
        breakdown: (["service", "model", "user", "owner", "credential_class"] as const)[
          i % 5
        ],
        top: i >= 5 && i < 6 ? 10 : i >= 11 ? 10 : 5,
      }),
    ),
    newPanel({ measure: "cost", breakdown: "service", top: 0, interval: "hour" }),
    newPanel({ measure: "requests", breakdown: "model", top: 20, interval: "hour" }),
  ];
  const split = buildAnalyticsBatchPlan(many);
  expect(split.chunks).toHaveLength(2);
  expect(split.chunks[0]).toHaveLength(ANALYTICS_BATCH_MAX_PANELS);
  expect(split.chunks[1]).toHaveLength(2);
  expect(split.chunks[1]!.every((spec) => spec.endsWith(":hour"))).toBe(true);
});
