import "@/i18n";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { expect, it, vi } from "vitest";
import { BillingTopUpHistory } from "./billing-topup-history";

vi.mock("@/hooks/use-billing", () => ({
  useTopUpHistory: () => ({
    isLoading: false,
    isError: false,
    data: {
      total: 1,
      topups: [{
        id: "prepayment",
        amount_credits: 100,
        status: "credits_available",
        created_at: "2026-11-19T00:00:00Z",
        receipt_available: false,
        stripe: {
          currency: "usd",
          subtotal_minor: 10_000,
          total_minor: 10_000,
          refunded_minor: 2_000,
          document_available: true,
          reversals: [{ returned_credits: 20 }],
        },
      }],
    },
  }),
  openInvoiceReceipt: vi.fn(),
  openStripePurchaseDocument: vi.fn(),
}));

it("shows the untaxed prepayment, refund and credit reversal without a tax line", () => {
  render(<BillingTopUpHistory />);
  expect(screen.getAllByText(/\$100\.00/).length).toBeGreaterThan(0);
  expect(screen.getAllByText("Refunded $20.00").length).toBeGreaterThan(0);
  expect(screen.getAllByText("Credits reversed: 20").length).toBeGreaterThan(0);
  expect(screen.queryByText(/Includes .* tax/)).not.toBeInTheDocument();
  expect(screen.getAllByRole("button", { name: "View purchase document" }).length).toBeGreaterThan(0);
});

it("returns focus to the period selector after choosing All time with the keyboard", async () => {
  const user = userEvent.setup();
  render(<BillingTopUpHistory presentation="panel" />);
  const period = screen.getByRole("combobox", { name: "Top-up history period" });
  period.focus();
  await user.keyboard("{Enter}{End}");
  const all = screen.getByRole("option", { name: "All time" });
  await waitFor(() => expect(all).toHaveFocus());
  await user.keyboard("{Enter}");
  await waitFor(() => expect(screen.getByRole("combobox")).toHaveTextContent("All time"));
  await waitFor(() => expect(screen.getByRole("combobox")).toHaveFocus());
});
