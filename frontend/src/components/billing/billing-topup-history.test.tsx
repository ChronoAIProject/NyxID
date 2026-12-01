import "@/i18n";
import { render, screen } from "@testing-library/react";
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
