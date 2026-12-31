import { act, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";
import { billingRow } from "@/test/billing-fixture";
import { BillingFundingChart } from "./billing-funding-chart";

import { appI18n } from "@/i18n";
import { translateUi } from "@/i18n/use-ui-translation";

afterEach(async () => {
  await appI18n.changeLanguage("en");
});

const freeFunding = {
  billable: false,
  estimated_credits_micros: 0,
  grant_credits_micros: 0,
  allowance_credits_micros: 0,
  wallet_credits_micros: 0,
};

const legendAmount = { selector: ".funding-legend-item strong" };

describe("BillingFundingChart", () => {
  it.each(["0", "1", "3"])("shows a wallet return alongside %s grant credits without shares", (grant) => {
    render(<BillingFundingChart rows={[billingRow({
      wallet_credits: "-1", grant_credits: grant, estimated_credits: String(Number(grant) - 1),
    })]} />);
    const chart = screen.getByRole("img");
    expect(chart).toHaveAccessibleName(/Wallet: -1 credits/);
    expect(chart.getAttribute("aria-label")).not.toContain("%");
    expect(chart.querySelector(".funding-segment")).toBeNull();
  });

  it("hides provisional shares until the whole selection settles", () => {
    const settled = billingRow({ funding_pending: false, allowance_credits: "1" });
    const pending = billingRow({ funding_pending: true, wallet_credits: "0.0081705" });
    const { rerender } = render(<BillingFundingChart rows={[settled, pending]} />);
    expect(screen.getByRole("status")).toHaveTextContent("Pending");
    expect(screen.queryByRole("img")).toBeNull();
    rerender(<BillingFundingChart rows={[settled]} />);
    expect(screen.queryByRole("status")).toBeNull();
    expect(screen.getByRole("img")).toBeInTheDocument();
  });

  it("uses exact fractional funding rather than truncated legacy micros", () => {
    render(
      <BillingFundingChart
        rows={[
          billingRow({
            estimated_credits: "0.00000000001",
            grant_credits: "0.000000000005",
            allowance_credits: "0.000000000003",
            wallet_credits: "0.000000000002",
            estimated_credits_micros: 0,
            grant_credits_micros: 0,
            allowance_credits_micros: 0,
            wallet_credits_micros: 0,
          }),
        ]}
      />,
    );
    expect(screen.getByRole("img")).toHaveAccessibleName(
      "Funding: Credit grants: <0.000001 credits (50%), Allowances: <0.000001 credits (30%), Wallet: <0.000001 credits (20%)",
    );
    expect(screen.queryByText(/unavailable/)).not.toBeInTheDocument();
  });

  it("labels incomplete composition as known funding and keeps unknown values unavailable", () => {
    render(
      <BillingFundingChart
        rows={[
          billingRow({
            estimated_credits: null,
            allowance_credits: null,
            wallet_credits: null,
            grant_credits: "1.5",
          }),
        ]}
      />,
    );
    expect(screen.getByRole("img")).toHaveAccessibleName(
      "Known funding: Credit grants: 1.5 credits (100%)",
    );
    expect(screen.getAllByText("Unavailable", legendAmount)).toHaveLength(2);
    expect(screen.getByText(/bar shows only known funding/)).toBeVisible();
  });

  it.each([
    ["legacy micros", {}],
    [
      "exact totals",
      {
        estimated_credits: "0",
        grant_credits: "0",
        allowance_credits: "0",
        wallet_credits: "0",
      },
    ],
  ])("announces explicit zero funding from %s without a funding share", (_, exact) => {
    render(
      <BillingFundingChart rows={[billingRow({ ...freeFunding, ...exact })]} />,
    );
    expect(screen.getByRole("img")).toHaveAccessibleName(
      "Funding: Credit grants: 0 credits, Allowances: 0 credits, Wallet: 0 credits",
    );
    expect(screen.getAllByText("0 credits")).toHaveLength(3);
    expect(screen.queryByText(/unavailable/)).not.toBeInTheDocument();
  });

  it.each([
    ["en", "Unavailable", "0 credits"],
    ["zh-CN", "不可用", "0 额度"],
  ])("localizes unavailable lanes without a unit in %s", async (locale, unavailable, zero) => {
    await appI18n.changeLanguage(locale);
    render(
      <BillingFundingChart
        rows={[
          billingRow({
            estimated_credits: null,
            grant_credits: "0",
            allowance_credits: null,
            wallet_credits: null,
          }),
        ]}
      />,
    );
    expect(screen.getByRole("img")).toHaveAccessibleName(
      translateUi("{{value}}: {{barLabel}}", {
        value: translateUi("Known funding"),
        barLabel: translateUi("{{label}}: {{value}} {{unit}}", {
          label: translateUi("Credit grants"),
          value: "0",
          unit: translateUi("credits"),
        }),
      }),
    );
    expect(screen.getByText(zero, legendAmount)).toBeVisible();
    expect(screen.getAllByText(unavailable, legendAmount)).toHaveLength(2);
    expect(screen.getByText(translateUi("Some funding values are unavailable. The bar shows only known funding and the displayed estimated cost remains a lower bound where marked ≥."))).toBeVisible();
  });

  it("keeps wholly unknown funding unavailable", () => {
    render(
      <BillingFundingChart
        rows={[
          billingRow({
            estimated_credits: null,
            grant_credits: null,
            allowance_credits: null,
            wallet_credits: null,
          }),
        ]}
      />,
    );
    expect(screen.getByRole("img")).toHaveAccessibleName(
      "Known funding: No known funding values for this period",
    );
    expect(screen.getAllByText("Unavailable", legendAmount)).toHaveLength(3);
    expect(screen.queryByText("0 credits")).not.toBeInTheDocument();
  });
});

it("updates the accessible funding name and legends in Chinese at render time", async () => {
  const view = render(
    <BillingFundingChart
      rows={[
        billingRow({
          grant_credits_micros: 5,
          allowance_credits_micros: 3,
          wallet_credits_micros: 2,
        }),
      ]}
    />,
  );
  await act(async () => {
    await appI18n.changeLanguage("zh-CN");
  });
  const label = screen.getByRole("img").getAttribute("aria-label")!;
  for (const key of ["Credit grants", "Allowances", "Wallet"]) {
    expect(label).toContain(translateUi(key));
    expect(
      view.container.querySelector(".funding-visual-legend"),
    ).toHaveTextContent(translateUi(key));
  }
  expect(view.container.textContent + label).not.toMatch(
    /Credit grants|Allowances|Wallet|credits|No known funding/,
  );
  view.rerender(<BillingFundingChart rows={[billingRow(freeFunding)]} />);
  const zeroLabel = screen.getByRole("img").getAttribute("aria-label")!;
  for (const lane of ["Credit grants", "Allowances", "Wallet"]) {
    expect(zeroLabel).toContain(`${translateUi(lane)}：0 ${translateUi("credits")}`);
  }
  expect(screen.getAllByText("0 额度")).toHaveLength(3);
  expect(zeroLabel).not.toMatch(/No known funding|没有已知|%/);
  view.rerender(<BillingFundingChart rows={[]} />);
  expect(screen.getByRole("img")).toHaveAccessibleName(
    translateUi("{{value}}: {{barLabel}}", {
      value: translateUi("Funding"),
      barLabel: translateUi("No known funding values for this period"),
    }),
  );
  expect(screen.getByRole("img").getAttribute("aria-label")).not.toMatch(
    /No known funding|credits/,
  );
  view.unmount();
});
