import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { BillingBill } from "./billing-bill";
import { currentBill, usageInvoices } from "@/test/billing-bill-fixture";
const mocks = vi.hoisted(() => ({
  bill: vi.fn(),
  history: vi.fn(),
  receipt: vi.fn(),
  original: vi.fn(),
  retry: vi.fn(),
}));
vi.mock("@/hooks/use-billing", () => ({
  BILLING_INVOICES_PAGE_SIZE: 10,
  useCurrentBill: mocks.bill,
  useBillingInvoices: mocks.history,
  downloadUsageInvoice: mocks.receipt,
  originalInvoiceReceiptUrl: mocks.original,
}));
const query = (data: unknown) => ({
  data,
  isLoading: false,
  isError: false,
  isFetching: false,
  refetch: mocks.retry,
});
beforeEach(() => {
  vi.clearAllMocks();
  mocks.bill.mockReturnValue(query(currentBill));
  mocks.history.mockReturnValue(query(usageInvoices));
});
afterEach(() => vi.restoreAllMocks());
describe("BillingBill", () => {
  it("caps charge rows while retaining the complete bill totals and reveals every line on demand", async () => {
    mocks.bill.mockReturnValue(query({
      ...currentBill,
      charges: Array.from({ length: 8 }, (_, index) => ({ ...currentBill.charges[0], name: `Charge ${index + 1}`, metric_code: `metric-${index}` })),
    }));
    render(<BillingBill enabled />);
    expect(screen.getAllByText(/^Charge \d$/)).toHaveLength(5);
    expect(screen.queryByText("Charge 8")).not.toBeInTheDocument();
    const totals = document.querySelector("dl")!.textContent;
    expect(totals).toContain("Total tax");
    expect(totals).toContain("Tax rounding");
    await userEvent.click(screen.getByRole("button", { name: "Show all" }));
    expect(screen.getAllByText(/^Charge \d$/)).toHaveLength(8);
    expect(document.querySelector("dl")!.textContent).toBe(totals);
    expect(screen.queryByRole("button", { name: "Show all" })).not.toBeInTheDocument();
  });
  it("shows charges, GST, rounding and prepaid invoice totals; downloads an owned receipt", async () => {
    render(<BillingBill enabled />);
    expect(screen.getByText("AI requests")).toBeInTheDocument();
    expect(screen.getAllByText("GST (9%)")).toHaveLength(2);
    expect(screen.getByText("Tax rounding")).toBeInTheDocument();
    expect(screen.getByText("Prepaid credits applied")).toBeInTheDocument();
    expect(
      screen.getByText(/Usage covered by grants or allowances is excluded/),
    ).toBeInTheDocument();
    await userEvent.click(
      screen.getByRole("button", { name: "Download receipt" }),
    );
    expect(mocks.receipt).toHaveBeenCalledWith("invoice-1", undefined);
  });
  it("uses the selected org for its bill, invoices and receipt", async () => {
    render(<BillingBill enabled ownerId="org" />);
    expect(mocks.bill).toHaveBeenCalledWith(true, "org");
    expect(mocks.history).toHaveBeenCalledWith(1, true, "org");
    await userEvent.click(screen.getByRole("button", { name: "Download receipt" }));
    expect(mocks.receipt).toHaveBeenCalledWith("invoice-1", "org");
  });
  it("uses currency amounts, trimmed rates, UTC dates and human payment labels", () => {
    const original = Date.prototype.toLocaleDateString;
    const dates = vi
      .spyOn(Date.prototype, "toLocaleDateString")
      .mockImplementation(function (this: Date, _locale, options) {
        return original.call(this, "en-US", options);
      });
    mocks.bill.mockReturnValue(
      query({
        ...currentBill,
        taxes: [{ ...currentBill.taxes[0], rate_percent: "9.000" }],
      }),
    );
    render(<BillingBill enabled />);
    expect(
      screen.getByText(
        new Intl.NumberFormat(undefined, {
          style: "currency",
          currency: "USD",
        }).format(10.91),
      ),
    ).toBeInTheDocument();
    expect(screen.getAllByText("GST (9%)")).toHaveLength(2);
    expect(screen.getByText(/10\/1\/2026 – 10\/31\/2026/)).toBeInTheDocument();
    expect(screen.getByText("9/30/2026 · Paid")).toBeInTheDocument();
    expect(dates).toHaveBeenCalledWith("en-US", { timeZone: "UTC" });
    expect(screen.queryByText(/succeeded/)).not.toBeInTheDocument();
  });
  it.each([
    ["pending", "Pending"],
    ["failed", "Failed"],
  ])("labels %s invoices as %s", (status, label) => {
    mocks.history.mockReturnValue(
      query({
        ...usageInvoices,
        invoices: [{ ...usageInvoices.invoices[0], payment_status: status }],
      }),
    );
    render(<BillingBill enabled />);
    expect(screen.getByText(new RegExp(`· ${label}$`))).toBeInTheDocument();
  });
  it("shows only aggregate tax when the breakdown is unavailable", () => {
    mocks.bill.mockReturnValue(
      query({
        ...currentBill,
        taxes: [],
        tax_breakdown_available: false,
        rounding: "0",
      }),
    );
    mocks.history.mockReturnValue(query({ ...usageInvoices, invoices: [] }));
    render(<BillingBill enabled />);
    expect(screen.getByText("Tax")).toBeInTheDocument();
    expect(screen.queryByText("GST (9%)")).not.toBeInTheDocument();
    expect(screen.queryByText("Tax rounding")).not.toBeInTheDocument();
  });
  it("has empty states for a new customer", () => {
    mocks.bill.mockReturnValue(query({ ...currentBill, charges: [] }));
    mocks.history.mockReturnValue(
      query({ ...usageInvoices, total: 0, invoices: [] }),
    );
    render(<BillingBill enabled />);
    expect(
      screen.getByText("No wallet-funded usage this billing period."),
    ).toBeInTheDocument();
    expect(
      screen.getByText(/No finalized usage invoices yet/),
    ).toBeInTheDocument();
  });
  it("provides independent retry actions and loading states", async () => {
    mocks.bill.mockReturnValue({ ...query(undefined), isError: true });
    mocks.history.mockReturnValue({ ...query(undefined), isLoading: true });
    render(<BillingBill enabled />);
    expect(
      screen.getByText("The current bill could not be loaded."),
    ).toBeInTheDocument();
    await userEvent.click(screen.getByRole("button", { name: /retry/i }));
    expect(mocks.retry).toHaveBeenCalledOnce();
  });
  it("does not expose bill UI before rollout is ready", () => {
    render(<BillingBill enabled={false} />);
    expect(screen.queryByText("Current bill")).not.toBeInTheDocument();
    expect(mocks.bill).toHaveBeenCalledWith(false, undefined);
    expect(mocks.history).toHaveBeenCalledWith(1, false, undefined);
  });
});

it("shows authoritative SGD equivalents, signed rounding and an explicitly labelled original fallback", async () => {
  mocks.history.mockReturnValue(query({ ...usageInvoices, invoices: [{ ...usageInvoices.invoices[0], sgd_equivalent: { currency: "SGD", fx_rate_id: "rate-1", fx_rate: "1.345", fx_effective_date: "2026-09-30", fx_source: "MAS", rounding_mode: "half_up_per_line", subtotal_cents: "1345", tax_cents: "122", rounding_adjustment_cents: "-1", total_cents: "1466", prepaid_credits_applied_cents: "1000", amount_due_cents: "466" } }] }));
  mocks.receipt.mockResolvedValue("original");
  mocks.original.mockResolvedValue("https://files.example.com/original.pdf");
  render(<BillingBill enabled ownerId="org" />);
  expect(screen.getByRole("region", { name: "SGD Equivalent Summary" })).toHaveTextContent("Rounding adjustment");
  expect(screen.getByText(/1 USD = 1.345 SGD/)).toHaveTextContent("Source: MAS");
  expect(screen.getByText(/Each amount is rounded half up/)).toBeInTheDocument();
  expect(screen.getByRole("region", { name: "SGD Equivalent Summary" })).toHaveTextContent("4.66");
  expect(screen.getByRole("region", { name: "SGD Equivalent Summary" })).toHaveTextContent("10.00");
  await userEvent.click(screen.getByRole("button", { name: "Download receipt" }));
  const fallback = await screen.findByRole("link", { name: "Download original invoice (without SGD summary)" });
  expect(fallback).toHaveAttribute("href", "https://files.example.com/original.pdf");
  expect(mocks.original).toHaveBeenCalledWith("invoice-1", "org");
});

it.each(["0", "-1"])("shows exact large SGD values and rounding visibility for %s cents", adjustment => {
  mocks.history.mockReturnValue(query({ ...usageInvoices, invoices: [{ ...usageInvoices.invoices[0], sgd_equivalent: { currency: "SGD", fx_rate_id: "rate-1", fx_rate: "1.345678901234", fx_effective_date: "2026-09-30", fx_source: "MAS", rounding_mode: "half_up_per_line", subtotal_cents: "9007199254740991", tax_cents: "0", rounding_adjustment_cents: adjustment, total_cents: "9223372036854775807", prepaid_credits_applied_cents: "0", amount_due_cents: "0" } }] }));
  render(<BillingBill enabled />);
  const summary = screen.getByRole("region", { name: "SGD Equivalent Summary" });
  expect(summary).toHaveTextContent("90,071,992,547,409.91");
  expect(summary).toHaveTextContent("92,233,720,368,547,758.07");
  expect(summary).toHaveTextContent("1.345678901234");
  if (adjustment === "0") expect(screen.queryByText("Rounding adjustment")).not.toBeInTheDocument();
  else {
    expect(screen.getByText("Rounding adjustment")).toBeInTheDocument();
    expect(summary).toHaveTextContent("-SGD 0.01");
  }
});
