import { render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it } from "vitest";
import { newPanel } from "@/lib/usage-analytics";
import { analyticsResponseSchema, type AnalyticsResult } from "@/schemas/usage-analytics";
import { usageStats } from "@/test/admin-usage-fixture";
import { ChartView } from "./chart-view";

const data: AnalyticsResult = {
  window: {
    from: "2026-09-18T00:00:00Z",
    to: "2026-09-19T00:00:00Z",
    period: "24h",
  },
  freshness: {
    rolled_up_through: "2026-09-19T00:00:00Z",
    tail_rows: 0,
    validated: true,
  },
  granularity: "hour",
  unit: "requests",
  total: 7,
  totals: usageStats(),
  points: [],
  series: [],
  slices: [
    {
      id: "service-1",
      label: "Example model",
      value: 7,
      unknown_cost_events: 0,
      is_other: false,
    },
  ],
};

it("plots a return as a signed bar for single and mixed categories", () => {
  const point = { bucket: data.window.from, value: -2, requests: 0, unknown_cost_events: 0 };
  const result = {
    ...data,
    unit: "microcredits",
    total: -2,
    totals: usageStats({ requests: 0, events: 1, gross_cost_micros: -2 }),
    points: [point],
    series: [{ label: "Sandbox", is_other: false, points: [point] }],
    slices: [{ ...data.slices[0]!, label: "Sandbox", value: -2 }],
  };
  const panel = newPanel({ title: "Funding", chart: "pie", measure: "cost" });
  const view = render(<ChartView data={analyticsResponseSchema.parse(result)} panel={panel} />);
  expect(screen.getByRole("img", { name: /Funding: bar chart/ })).toBeVisible();
  expect(screen.queryByText(/No usage|No positive values/)).toBeNull();
  expect(screen.getByRole("table")).toHaveTextContent("-0.000002");
  const mixed = { ...result, total: 5, slices: [...result.slices, data.slices[0]!] };
  view.rerender(<ChartView data={mixed} panel={panel} />);
  expect(screen.getByRole("img", { name: /Funding: bar chart/ })).toBeVisible();
  expect(analyticsResponseSchema.safeParse({ ...result, unit: "new_unit" }).success).toBe(true);
  for (const invalid of [{ requests: -1 }, { unknown_cost_events: -1 }]) {
    expect(analyticsResponseSchema.safeParse({
      ...result, points: [{ ...point, ...invalid }],
    }).success).toBe(false);
  }
});

it("shows the plotted data table by default", () => {
  render(
    <ChartView
      data={data}
      panel={newPanel({
        title: "Request traffic",
        chart: "bar",
        measure: "requests",
      })}
    />,
  );
  const table = screen.getByRole("table", { name: "Request traffic data" });
  expect(table).toBeVisible();
  expect(within(table).getByText("Example model")).toBeVisible();
  expect(screen.queryByText("View data table")).not.toBeInTheDocument();
});

it("opens and closes the data table in accordion mode", async () => {
  render(
    <ChartView
      data={data}
      panel={newPanel({
        title: "Request traffic",
        chart: "bar",
        measure: "requests",
        table_display: "accordion",
      })}
    />,
  );
  const table = screen.getByRole("table", {
    name: "Request traffic data",
    hidden: true,
  });
  const toggle = screen.getByText("Data table");
  expect(table).not.toBeVisible();
  await userEvent.click(toggle);
  expect(table).toBeVisible();
  await userEvent.click(toggle);
  expect(table).not.toBeVisible();
});
