import { appI18n } from "@/i18n";
import { act, render as renderReact, screen, waitFor, within } from "@testing-library/react";
import { expect, it } from "vitest";
import userEvent from "@testing-library/user-event";
import { TooltipProvider } from "@/components/ui/tooltip";
import { number, timestamp } from "@/lib/billing-display";
import type { UserAllowanceBalance } from "@/schemas/billing-credits";
import { BillingAllowanceBenefits } from "./billing-allowance-benefits";
import {
  billingAllowance,
  billingCatalog,
  billingExpandedAllowances,
} from "@/test/billing-fixture";
import type { ReactNode } from "react";
const render = (node: ReactNode) =>
  renderReact(node, { wrapper: TooltipProvider });

const nextPeriodStart = "2026-12-11T00:00:00Z";
const nextPeriodEnd = "2026-12-12T00:00:00Z";

function allowanceBenefits(allowances: readonly UserAllowanceBalance[]) {
  return <BillingAllowanceBenefits allowances={allowances} catalog={billingCatalog} />;
}

function rollOver(rows: readonly UserAllowanceBalance[]) {
  return rows.map((row, index) => {
    const consumed = 234_500 + index;
    const held = 123_400 + index;
    return {
      ...row,
      period_start: nextPeriodStart,
      period_end: nextPeriodEnd,
      consumed_quantity: consumed,
      reserved_quantity: held,
      remaining_quantity: row.allowance.quantity - consumed - held,
    };
  });
}

async function openMetricPicker() {
  await userEvent.click(screen.getByRole("button", { name: "Filter metrics" }));
  return within(screen.getByRole("dialog", { name: "Choose metrics" }));
}

function allowanceInspector() {
  return within(screen.getByRole("region", { name: "Selected allowance balances" }));
}

const emptySelection = "Select metrics to inspect allowance balances.";

it("groups allowances by display name, shows only consumed usage, and expands exact balances", async () => {
  const metrics = [
    "input_tokens",
    "output_tokens",
    "cache_read_tokens",
    "cache_write_tokens",
    "images",
  ] as const;
  const fixture = {
    data: { allowances: metrics.map((metric) => billingAllowance(metric)) },
  };
  render(
    <BillingAllowanceBenefits
      allowances={fixture.data.allowances}
      catalog={billingCatalog}
    />,
  );
  expect(screen.getByText("Example LLM")).toBeVisible();
  expect(screen.queryByText("example-llm")).not.toBeInTheDocument();
  expect(
    screen.getAllByText("Resets / expires", { selector: "dt" })[0],
  ).not.toBeVisible();
  const meter = screen.getByRole("meter", {
    name: "Example LLM free usage used",
  });
  expect(meter).toHaveAttribute(
    "aria-valuetext",
    "10% used; Input tokens 10% used; Output tokens 10% used; Cache-read tokens 10% used; Cache-write tokens 10% used; Images 10% used",
  );
  expect(
    screen.getByText("10% used", {
      selector: ".stacked-meter > .benefit-meter-caption",
    }),
  ).toBeInTheDocument();
  await userEvent.click(screen.getByText("Example LLM"));
  expect(
    screen.getAllByText("800").some((el) => el.closest("details")?.open),
  ).toBe(true);
});

it("restores keyboard focus to the metric that opened the picker", async () => {
  const user = userEvent.setup();
  render(<BillingAllowanceBenefits allowances={[billingAllowance(), billingAllowance("images")]} catalog={billingCatalog} />);
  await user.click(screen.getByText("Example LLM"));
  const filter = screen.getByRole("button", { name: "Filter metrics" });
  await user.click(filter);
  await user.click(screen.getByRole("checkbox", { name: /^images/ }));
  await user.click(screen.getByRole("button", { name: "Done" }));
  await waitFor(() => expect(filter).toHaveFocus());

  const images = screen.getByRole("button", { name: "Edit metric filter: images" });
  images.focus();
  await user.keyboard("{Enter}{Escape}");
  await waitFor(() => expect(images).toHaveFocus());

  const tokens = screen.getByRole("button", { name: "Edit metric filter: input tokens" });
  tokens.focus();
  await user.keyboard(" ");
  const done = screen.getByRole("button", { name: "Done" });
  done.focus();
  await user.keyboard("{Enter}");
  await waitFor(() => expect(tokens).toHaveFocus());

  await user.keyboard("{Enter}");
  await user.click(screen.getByRole("checkbox", { name: /^input tokens/ }));
  await user.click(screen.getByRole("button", { name: "Done" }));
  await waitFor(() => expect(filter).toHaveFocus());
});

it.each([
  ["input tokens", "{Enter}"],
  ["output tokens", "{Enter}"],
  ["output tokens", "[Space]"],
])("returns focus to Filter metrics after removing the last chip (%s, %s)", async (metric, key) => {
  const user = userEvent.setup();
  render(allowanceBenefits([billingAllowance("input_tokens"), billingAllowance("output_tokens")]));
  await user.click(screen.getByText("Example LLM"));
  const filter = screen.getByRole("button", { name: "Filter metrics" });
  await user.click(filter);
  const picker = within(screen.getByRole("dialog", { name: "Choose metrics" }));
  await user.click(picker.getByRole("button", { name: "Clear" }));
  await user.click(picker.getByRole("checkbox", { name: new RegExp(metric) }));
  await user.click(picker.getByRole("button", { name: "Done" }));
  await waitFor(() => expect(filter).toHaveFocus());

  const remove = screen.getByRole("button", { name: `Remove metric: ${metric}` });
  remove.focus();
  await user.keyboard(key);
  expect(allowanceInspector().getByText(emptySelection)).toBeVisible();
  expect(document.activeElement).toBe(filter);
  await user.tab();
  expect(document.activeElement).toBe(allowanceInspector().getByRole("button", { name: emptySelection }));
  await user.keyboard("{Enter}");
  expect(screen.getByRole("dialog", { name: "Choose metrics" })).toBeVisible();
});

it("keeps keyboard focus on the remaining chip after removing the first metric", async () => {
  const user = userEvent.setup();
  render(allowanceBenefits([billingAllowance("input_tokens"), billingAllowance("output_tokens")]));
  await user.click(screen.getByText("Example LLM"));
  const filter = screen.getByRole("button", { name: "Filter metrics" });
  await user.click(filter);
  const picker = within(screen.getByRole("dialog", { name: "Choose metrics" }));
  await user.click(picker.getByRole("checkbox", { name: /^output tokens/ }));
  await user.click(picker.getByRole("button", { name: "Done" }));
  await waitFor(() => expect(filter).toHaveFocus());

  const remove = screen.getByRole("button", { name: "Remove metric: input tokens" });
  remove.focus();
  await user.keyboard("{Enter}");
  expect(remove).not.toBeInTheDocument();
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Edit metric filter: output tokens" }));
  await user.tab();
  expect(document.activeElement).toBe(screen.getByRole("button", { name: "Remove metric: output tokens" }));
});

it("does not move focus to Filter metrics on mouse removal", async () => {
  const user = userEvent.setup();
  render(allowanceBenefits([billingAllowance()]));
  await user.click(screen.getByText("Example LLM"));
  await user.click(screen.getByRole("button", { name: "Remove metric: input tokens" }));
  expect(allowanceInspector().getByText(emptySelection)).toBeVisible();
  expect(screen.getByRole("button", { name: "Filter metrics" })).not.toHaveFocus();
});

it("selects multiple allowance metrics without hiding separate limits, exhaustion, or reservations", async () => {
  const fixture = {
    data: { allowances: billingExpandedAllowances() },
  };
  render(
    <BillingAllowanceBenefits
      allowances={fixture.data.allowances}
      catalog={billingCatalog}
    />,
  );
  await userEvent.click(screen.getByText("Example LLM"));
  const inspector = screen.getByRole("region", {
    name: "Selected allowance balances",
  });
  expect(within(inspector).getByText("input tokens")).toBeVisible();
  expect(within(inspector).getAllByText("Limit")).toHaveLength(2);
  expect(
    within(inspector).getAllByText("1,000,000", { selector: "dd" }),
  ).toHaveLength(2);
  expect(within(inspector).getByText("100,000,000")).toBeVisible();
  expect(within(inspector).getByText("95,250,308")).toBeVisible();
  expect(within(inspector).getByText("536,202")).toBeVisible();
  expect(
    within(inspector).getByRole("meter", {
      name: "input tokens allowance 1 used",
    }),
  ).toHaveAttribute("aria-valuenow", "100");
  expect(
    within(inspector).getByRole("meter", {
      name: "input tokens allowance 2 used",
    }),
  ).toHaveAttribute("aria-valuenow", "4.21349");
  expect(
    within(inspector).getByRole("meter", {
      name: "input tokens allowance 2 used",
    }),
  ).toHaveAttribute("aria-valuetext", "4.21% used; 536,202 held");
  expect(within(inspector).getAllByText("Resets / expires")).toHaveLength(1);
  expect(
    within(inspector).queryByText("output tokens"),
  ).not.toBeInTheDocument();
  await userEvent.click(screen.getByRole("button", { name: "Filter metrics" }));
  const picker = within(screen.getByRole("dialog"));
  const output = picker.getByRole("checkbox", { name: /^output tokens/ });
  await userEvent.click(output);
  expect(output).toBeChecked();
  expect(within(inspector).getByText("output tokens")).toBeVisible();
  await userEvent.click(picker.getByRole("button", { name: "Done" }));
  expect(within(inspector).getByText("output tokens")).toBeVisible();
  expect(within(inspector).getByText("input tokens")).toBeVisible();
  expect(within(inspector).getAllByText("Limit")).toHaveLength(4);
  await userEvent.click(screen.getByRole("button", { name: "Filter metrics" }));
  await userEvent.click(
    within(screen.getByRole("dialog")).getByRole("checkbox", {
      name: /^images/,
    }),
  );
  await userEvent.click(
    within(screen.getByRole("dialog")).getByRole("button", {
      name: "Done",
    }),
  );
  expect(within(inspector).getByText("images")).toBeVisible();
  await userEvent.click(
    screen.getByRole("button", { name: "Remove metric: images" }),
  );
  expect(within(inspector).queryByText("images")).not.toBeInTheDocument();
});

it("keeps different allowance windows separate and pages large groups", async () => {
  const base = billingAllowance();
  const fixture = {
    data: {
      allowances: [
        ...Array.from({ length: 7 }, (_, index) => ({
          ...base,
          allowance: { ...base.allowance, id: `daily-${index}` },
        })),
        {
          ...base,
          period_end: null,
          allowance: {
            ...base.allowance,
            id: "one-time",
            recurrence: "one_time" as const,
          },
        },
      ],
    },
  };
  const { rerender } = render(
    <BillingAllowanceBenefits
      allowances={fixture.data.allowances}
      catalog={billingCatalog}
    />,
  );
  await userEvent.click(screen.getByText("Example LLM"));
  const inspector = screen.getByRole("region", {
    name: "Selected allowance balances",
  });
  expect(within(inspector).getAllByText("Limit")).toHaveLength(5);
  await userEvent.click(
    screen.getByRole("button", { name: "Next allowances" }),
  );
  expect(within(inspector).getAllByText("Limit")).toHaveLength(2);
  expect(within(inspector).getByText("Allowance 6")).toBeVisible();
  rerender(allowanceBenefits([
    ...fixture.data.allowances.slice(0, 7).map((row) => ({
      ...row,
      period_start: nextPeriodStart,
      period_end: nextPeriodEnd,
    })),
    fixture.data.allowances[7]!,
  ]));
  expect(within(inspector).getAllByText("Limit")).toHaveLength(5);
  expect(within(inspector).getByText("Allowance 1")).toBeVisible();
  expect(within(inspector).queryByText("Allowance 6")).not.toBeInTheDocument();
  expect(within(inspector).getByText(timestamp(nextPeriodEnd))).toBeVisible();
  await userEvent.click(screen.getByRole("button", { name: "Filter metrics" }));
  const picker = within(screen.getByRole("dialog"));
  await userEvent.click(picker.getByRole("button", { name: "Clear" }));
  await userEvent.click(
    picker.getByRole("checkbox", { name: /^input tokens · one time/ }),
  );
  await userEvent.click(picker.getByRole("button", { name: "Done" }));
  expect(within(inspector).getAllByText("Limit")).toHaveLength(1);
  expect(within(inspector).getByText("No reset or expiry")).toBeVisible();
  expect(within(inspector).queryByText("7,000")).not.toBeInTheDocument();
});

it("retains all selected allowance metrics when the daily period rolls over", async () => {
  const rows = billingExpandedAllowances();
  const { rerender } = render(allowanceBenefits(rows));
  const service = screen.getByText("Example LLM");
  await userEvent.click(service);
  let picker = await openMetricPicker();
  for (const option of picker.getAllByRole("checkbox", { checked: false })) {
    await userEvent.click(option);
  }
  await userEvent.click(picker.getByRole("button", { name: "Done" }));
  expect(screen.getAllByRole("button", { name: /^Remove metric:/ })).toHaveLength(5);
  expect(allowanceInspector().getAllByText("Limit")).toHaveLength(10);
  const oldStart = timestamp(rows[0]!.period_start);
  const oldEnd = timestamp(rows[0]!.period_end!);
  expect(allowanceInspector().getAllByText(oldStart)).toHaveLength(5);
  expect(allowanceInspector().getAllByText(oldEnd)).toHaveLength(5);

  const refreshed = rollOver(rows);
  rerender(allowanceBenefits(refreshed));

  expect(service.closest("details")).toHaveAttribute("open");
  expect(screen.getAllByRole("button", { name: /^Remove metric:/ })).toHaveLength(5);
  const inspector = allowanceInspector();
  expect(inspector.getAllByText("Limit")).toHaveLength(10);
  expect(inspector.getAllByText(timestamp(nextPeriodStart))).toHaveLength(5);
  expect(inspector.getAllByText(timestamp(nextPeriodEnd))).toHaveLength(5);
  expect(inspector.queryByText(oldStart)).not.toBeInTheDocument();
  expect(inspector.queryByText(oldEnd)).not.toBeInTheDocument();
  expect(inspector.queryByText("536,202")).not.toBeInTheDocument();
  expect(inspector.queryByText("4,213,490")).not.toBeInTheDocument();
  expect(inspector.queryByText("95,250,308")).not.toBeInTheDocument();
  expect(inspector.queryByText(emptySelection)).not.toBeInTheDocument();
  for (const row of refreshed) {
    for (const counter of [row.consumed_quantity, row.reserved_quantity, row.remaining_quantity]) {
      expect(inspector.getByText(number(counter), { selector: "dd" })).toBeVisible();
    }
  }
  picker = await openMetricPicker();
  expect(picker.getAllByRole("checkbox", { checked: true })).toHaveLength(5);
});

it("preserves only the selected subset across rollover and response reordering", async () => {
  const rows = billingExpandedAllowances();
  const { rerender } = render(allowanceBenefits(rows));
  await userEvent.click(screen.getByText("Example LLM"));
  let picker = await openMetricPicker();
  await userEvent.click(picker.getByRole("checkbox", { name: /^images/ }));
  await userEvent.click(picker.getByRole("button", { name: "Done" }));

  const refreshed = rollOver(rows).reverse();
  rerender(allowanceBenefits(refreshed));

  expect(screen.getAllByRole("button", { name: /^Remove metric:/ })).toHaveLength(2);
  const inspector = allowanceInspector();
  expect(inspector.getAllByText("Limit")).toHaveLength(4);
  expect(inspector.getByText("input tokens")).toBeVisible();
  expect(inspector.getByText("images")).toBeVisible();
  expect(inspector.getByText(number(refreshed[0]!.remaining_quantity))).toBeVisible();
  picker = await openMetricPicker();
  expect(picker.getByRole("checkbox", { name: /^input tokens/ })).toBeChecked();
  expect(picker.getByRole("checkbox", { name: /^images/ })).toBeChecked();
  expect(picker.getAllByRole("checkbox", { checked: false })).toHaveLength(3);
});

it("keeps an explicitly cleared allowance selection empty after rollover", async () => {
  const rows = billingExpandedAllowances();
  const { rerender } = render(allowanceBenefits(rows));
  await userEvent.click(screen.getByText("Example LLM"));
  let picker = await openMetricPicker();
  await userEvent.click(picker.getByRole("checkbox", { name: /^images/ }));
  await userEvent.click(picker.getByRole("button", { name: "Clear" }));
  await userEvent.click(picker.getByRole("button", { name: "Done" }));

  rerender(allowanceBenefits(rollOver(rows)));

  expect(screen.queryByRole("button", { name: /^Remove metric:/ })).not.toBeInTheDocument();
  expect(allowanceInspector().queryByText("Limit")).not.toBeInTheDocument();
  expect(allowanceInspector().getByText(emptySelection)).toBeVisible();
  picker = await openMetricPicker();
  expect(picker.getAllByRole("checkbox", { checked: false })).toHaveLength(5);
});

it("does not transfer the selection when an allowance is removed from a group", async () => {
  const rows = billingExpandedAllowances();
  const { rerender } = render(allowanceBenefits(rows));
  await userEvent.click(screen.getByText("Example LLM"));
  expect(allowanceInspector().getAllByText("Limit")).toHaveLength(2);

  rerender(allowanceBenefits(rows.filter((row) => row.allowance.id !== "input_tokens-small")));

  expect(screen.queryByRole("button", { name: "Remove metric: input tokens" })).not.toBeInTheDocument();
  expect(allowanceInspector().getByText(emptySelection)).toBeVisible();
  const picker = await openMetricPicker();
  expect(picker.getByRole("checkbox", { name: /^input tokens/ })).not.toBeChecked();
});

it("keeps same-metric windows separate while preserving the selected allowance identity", async () => {
  const daily = billingAllowance();
  const [first, second] = [
    { date: "2026-09-01T00:00:00Z", quantity: 2_000 },
    { date: "2026-09-02T00:00:00Z", quantity: 3_000 },
  ].map(({ date, quantity }) => billingAllowance("input_tokens", {
    allowance: { ...daily.allowance, id: date, recurrence: "one_time", created_at: date, quantity },
    period_start: date,
    period_end: null,
    remaining_quantity: quantity - 200,
  }));
  const { rerender } = render(allowanceBenefits([daily, first!, second!]));
  await userEvent.click(screen.getByText("Example LLM"));
  let picker = await openMetricPicker();
  const oneTimeOptions = picker.getAllByRole("checkbox", { name: /^input tokens · one time/ });
  await userEvent.click(oneTimeOptions[0]!);
  await userEvent.click(picker.getByRole("button", { name: "Done" }));

  const nextDaily = billingAllowance("input_tokens", {
    period_start: nextPeriodStart,
    period_end: nextPeriodEnd,
  });
  rerender(allowanceBenefits([second!, first!, nextDaily]));

  const inspector = allowanceInspector();
  expect(inspector.getAllByText("Limit")).toHaveLength(2);
  expect(inspector.getByText("1,000")).toBeVisible();
  expect(inspector.getByText("2,000")).toBeVisible();
  expect(inspector.getByText(timestamp(first!.period_start))).toBeVisible();
  expect(inspector.getByText(timestamp(nextPeriodEnd))).toBeVisible();
  expect(inspector.queryByText("3,000")).not.toBeInTheDocument();
  picker = await openMetricPicker();
  expect(picker.getByRole("checkbox", { name: /^input tokens · daily/ })).toBeChecked();
  const unselected = picker.getByRole("checkbox", { name: /^input tokens · one time/, checked: false });
  expect(unselected).toHaveTextContent(timestamp(second!.period_start));
  await userEvent.click(unselected);
  await userEvent.click(picker.getByRole("button", { name: "Done" }));
  expect(inspector.getAllByText("Limit")).toHaveLength(3);
  expect(inspector.getByText("3,000")).toBeVisible();
  expect(inspector.getByText(timestamp(second!.period_start))).toBeVisible();
});

it.each([
  ["zh-CN", "图片", "剩余"],
  ["zh-TW", "圖片", "剩餘"],
])("localizes unused quota, remaining units and meter descriptions in %s", async (language, metric, left) => {
  const balance = billingAllowance("images", {
    total_quantity: 2, consumed_quantity: 0, reserved_quantity: 0, remaining_quantity: 2,
  });
  try {
    await appI18n.changeLanguage(language);
    render(<BillingAllowanceBenefits allowances={[balance]} catalog={billingCatalog} />);
    expect(screen.getByText("未使用")).toBeVisible();
    expect(screen.getByTitle(`${metric} · 已使用 0% · ${left} 2 / 2`)).toHaveTextContent(`${left} 2`);
    expect(screen.getByRole("meter", { name: /Example LLM/ })).toHaveAttribute("aria-valuetext", expect.stringContaining(`${metric} 已使用 0%`));
    await userEvent.click(screen.getByText("Example LLM"));
    expect(screen.getByRole("meter", { name: new RegExp(metric) })).toHaveAttribute("aria-valuetext", "已使用 0%");
  } finally {
    await act(() => appI18n.changeLanguage("en"));
  }
});

it.each([
  ["en", "daily", "one time", "Filter metrics", "2 allowances · 1 used up", "1 allowance"],
  ["zh-CN", "每日", "一次性", "筛选指标", "2 项免费配额 · 1 项已用完", "1 项免费配额"],
  ["zh-TW", "每日", "一次性", "篩選指標", "2 項免費配額 · 1 項已用完", "1 項免費配額"],
])("shows allowance recurrence, counts and exhaustion in %s", async (language, daily, once, filter, exhausted, single) => {
  const dailyRows = billingExpandedAllowances().filter((row) => row.allowance.metric === "input_tokens");
  const oneTime = billingAllowance();
  oneTime.allowance.recurrence = "one_time";
  try {
    await appI18n.changeLanguage(language);
    render(allowanceBenefits([...dailyRows, oneTime]));
    await userEvent.click(screen.getByText("Example LLM"));
    expect.soft(within(screen.getByRole("region")).queryByText(daily)).toBeVisible();
    await userEvent.click(screen.getByRole("button", { name: filter }));
    const picker = within(screen.getByRole("dialog"));
    expect.soft(picker.queryByText(`${daily} · ${exhausted}`)).toBeVisible();
    expect(picker.getByRole("checkbox", { name: new RegExp(` · ${once} · `) }))
      .toHaveTextContent(`${once} · ${single}`);
  } finally {
    await act(() => appI18n.changeLanguage("en"));
  }
});

it.each([
  ["en", "weekly", "About free usage", "Your allowances reset weekly."],
  ["zh-CN", "monthly", "关于 免费用量", "你的免费配额每月重置。"],
  ["zh-TW", "weekly", "關於 免費用量", "你的免費配額每週重設。"],
] as const)("shows the reset schedule in the %s allowance tooltip", async (language, recurrence, about, reset) => {
  const row = billingAllowance();
  row.allowance.recurrence = recurrence;
  try {
    await appI18n.changeLanguage(language);
    render(allowanceBenefits([row]));
    await userEvent.click(screen.getByRole("button", { name: about }));
    expect(await screen.findByRole("tooltip")).toHaveTextContent(reset);
  } finally {
    await act(() => appI18n.changeLanguage("en"));
  }
});
