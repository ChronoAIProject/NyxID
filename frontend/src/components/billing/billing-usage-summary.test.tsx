import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, expect, it } from "vitest";
import { appI18n } from "@/i18n";
import { billingRow } from "@/test/billing-fixture";
import { BillingUsageSummary } from "./billing-usage-summary";

afterEach(async () => {
  cleanup();
  await appI18n.changeLanguage("en");
});

const requests = billingRow({ metric: "requests", quantity: 31, requests: 31, bytes: 0 });

function imageAndDataValue(label = "Images · Data") {
  return screen.getByText(label, { selector: "dt" }).nextElementSibling;
}

it("reports images and data as unmetered for returned request-only usage", () => {
  render(<BillingUsageSummary rows={[requests]} />);
  expect(screen.getByText("Metered requests").parentElement).toHaveTextContent("31 requests");
  expect(imageAndDataValue()?.textContent).toBe("Not metered · Not metered");
});

it("reports requests as unmetered when the selection has no request metric", () => {
  render(<BillingUsageSummary rows={[
    billingRow({ metric: "input_tokens", quantity: 1_200 }),
    billingRow({ metric: "output_tokens", quantity: 300 }),
  ]} />);
  const activity = screen.getByText("Metered requests").parentElement;
  expect(activity).toHaveTextContent("— Not metered");
  expect(activity).not.toHaveTextContent("0 requests");
});

it("displays an explicit zero request count as a measurement", () => {
  render(<BillingUsageSummary rows={[billingRow({ metric: "requests", quantity: 0 })]} />);
  expect(screen.getByText("Metered requests").parentElement).toHaveTextContent("0 requests");
});

it("reports images and data as unmetered when no usage rows are returned", () => {
  render(<BillingUsageSummary rows={[]} />);
  expect(imageAndDataValue()?.textContent).toBe("Not metered · Not metered");
});

it("displays explicit zero images and bytes as numeric measurements", () => {
  render(<BillingUsageSummary rows={[
    requests,
    billingRow({ metric: "images", quantity: 0 }),
    billingRow({ metric: "bytes", quantity: 0 }),
  ]} />);
  expect(imageAndDataValue()?.textContent).toBe("0 · 0 bytes");
});

it("uses each metric's own rows and sums quantities across those rows", () => {
  const images = billingRow({ metric: "images", quantity: 3 });
  const bytes = billingRow({ metric: "bytes", quantity: 1_024 });
  const { rerender } = render(<BillingUsageSummary rows={[requests, images]} />);
  expect(imageAndDataValue()?.textContent).toBe("3 · Not metered");

  rerender(<BillingUsageSummary rows={[requests, bytes]} />);
  expect(imageAndDataValue()?.textContent).toBe("Not metered · 1,024 bytes");

  rerender(<BillingUsageSummary rows={[
    requests, images, bytes, { ...images, quantity: 2 }, { ...bytes, quantity: 512 },
  ]} />);
  expect(imageAndDataValue()?.textContent).toBe("5 · 1,536 bytes");
});

it("updates the absence label and only attaches the byte unit to a number", async () => {
  const images = billingRow({ metric: "images", quantity: 3 });
  const { rerender } = render(<BillingUsageSummary rows={[requests, images]} />);
  expect(imageAndDataValue()?.textContent).toBe("3 · Not metered");

  await act(() => appI18n.changeLanguage("zh-CN"));
  expect(imageAndDataValue("图片 · 数据")?.textContent).toBe("3 · 未计量");

  await act(() => appI18n.changeLanguage("zh-TW"));
  expect(imageAndDataValue("圖片 · 資料")?.textContent).toBe("3 · 未計量");

  rerender(<BillingUsageSummary rows={[requests, billingRow({ metric: "bytes", quantity: 0 })]} />);
  expect(imageAndDataValue("圖片 · 資料")?.textContent).toBe("未計量 · 0 位元組");
});

it("keeps the compact summary limited to spend and covered benefits", () => {
  render(<BillingUsageSummary rows={[requests]} compact />);
  expect(screen.getByRole("heading", { name: "Spend" })).toBeVisible();
  expect(screen.getByRole("heading", { name: "Covered by benefits" })).toBeVisible();
  expect(screen.queryByText("Images · Data")).not.toBeInTheDocument();
});
