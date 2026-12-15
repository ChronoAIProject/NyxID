import { act, render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { afterEach, expect, it } from "vitest";
import { appI18n } from "@/i18n";
import { translateUi } from "@/i18n/use-ui-translation";
import { billingRow } from "@/test/billing-fixture";
import { TooltipProvider } from "@/components/ui/tooltip";
import { BillingQuantityChart, type QuantityChartSelection } from "./billing-quantity-chart";
import { BillingUsageExplorer } from "./billing-usage-explorer";

afterEach(async () => {
  await appI18n.changeLanguage("en");
});
it("localizes missing quantities in the accessible graph description when language changes", async () => {
  const view = render(
    <TooltipProvider>
      <BillingUsageExplorer
        view="charts"
        dimension="service"
        onDimensionChange={() => {}}
        catalog={[]}
        rows={[
          billingRow({
            service_slug: "Service A",
            metric: "input_tokens",
            quantity: 10,
          }),
          billingRow({
            service_slug: "Service B",
            metric: "output_tokens",
            quantity: 5,
          }),
        ]}
      />
    </TooltipProvider>,
  );
  const user = userEvent.setup();
  await user.click(screen.getByRole("button", { name: "Filter metrics" }));
  await user.click(screen.getByRole("checkbox", { name: /output tokens/ }));
  await user.click(screen.getByRole("button", { name: "Done" }));
  const graph = screen.getByRole("img", { name: /by service/ });
  const english = graph.getAttribute("aria-label");
  expect(english).toContain("Service B: input tokens not recorded");
  await act(async () => {
    await appI18n.changeLanguage("zh-CN");
  });
  expect(graph).toHaveAccessibleName(
    expect.stringContaining(translateUi("not recorded")),
  );
  expect(graph.getAttribute("aria-label")).not.toContain("not recorded");
  expect(graph.getAttribute("aria-label")).toContain("Service B");
  await act(async () => {
    await appI18n.changeLanguage("en");
  });
  expect(graph.getAttribute("aria-label")).toBe(english);
  view.unmount();
});

it.each([
  ["zh-CN", "清除筛选器", "筛选指标", "无", "数量", "比较"],
  ["zh-TW", "清除篩選器", "篩選指標", "無", "數量", "比較"],
])("localizes the cleared metric summary, chart axis and region in %s", async (language, clear, filter, none, quantity, comparison) => {
  await appI18n.changeLanguage(language);
  render(<TooltipProvider><OverviewChart /></TooltipProvider>);
  await userEvent.click(screen.getByRole("button", { name: clear }));
  expect(screen.getByRole("button", { name: filter })).toHaveTextContent(none);
  expect(screen.getByText(quantity)).toBeVisible();
  expect(screen.getByRole("region", { name: `${quantity} ${comparison}` })).toBeVisible();
});

function OverviewChart() {
  const [selection, setSelection] = useState<QuantityChartSelection>({});
  return (
    <BillingQuantityChart
      overview
      selection={selection}
      onSelectionChange={setSelection}
      catalog={[]}
      rows={[billingRow()]}
    />
  );
}
