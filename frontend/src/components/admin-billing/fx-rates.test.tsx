import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { beforeEach, expect, it, vi } from "vitest";
import {
  createFxRateSchema,
  rederiveFxSchema,
} from "@/schemas/billing-fx-rates";
import { BillingFxRates } from "./fx-rates";

const fxRate = {
  id: "fx-1",
  base_currency: "USD",
  quote_currency: "SGD",
  rate_decimal: "1.234567890001",
  effective_date: "2026-12-01",
  source: "Finance approved",
  status: "active",
  superseded_by_id: null,
  created_at: "2026-12-01T00:00:00Z",
};
const mock = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", async (original) => ({
  ...(await original<typeof import("@/lib/api-client")>()),
  api: mock,
}));
beforeEach(() => {
  mock.get.mockReset().mockResolvedValue([fxRate]);
  mock.post.mockReset().mockResolvedValue(fxRate);
});
it("creates an exact immutable exchange rate only after review", async () => {
  render(
    <QueryClientProvider
      client={
        new QueryClient({ defaultOptions: { queries: { retry: false } } })
      }
    >
      <BillingFxRates />
    </QueryClientProvider>,
  );
  expect(
    await screen.findByText(/1 USD = 1\.234567890001 SGD/),
  ).toBeInTheDocument();
  const user = userEvent.setup();
  await user.type(
    screen.getAllByLabelText("SGD per USD")[0]!,
    "1.345678900001",
  );
  await user.type(screen.getByLabelText("Effective date"), "2026-12-03");
  await user.type(screen.getByLabelText("Source"), "Finance");
  await user.click(
    screen.getByRole("button", { name: "Create exchange rate" }),
  );
  expect(mock.post).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() =>
    expect(mock.post).toHaveBeenCalledWith("/admin/billing/fx-rates", {
      base_currency: "USD",
      quote_currency: "SGD",
      rate_decimal: "1.345678900001",
      effective_date: "2026-12-03",
      source: "Finance",
    }),
  );
});
it("rejects invalid FX values, dates and unbounded invoice corrections", () => {
  const body = {
    base_currency: "USD",
    quote_currency: "SGD",
    rate_decimal: "1.3",
    effective_date: "2026-12-01",
    source: "Finance",
  };
  for (const rate_decimal of ["0", "100.000000000001", "1e2", "bad"])
    expect(
      createFxRateSchema.safeParse({ ...body, rate_decimal }).success,
    ).toBe(false);
  expect(
    createFxRateSchema.safeParse({ ...body, effective_date: "2026-02-30" })
      .success,
  ).toBe(false);
  expect(
    createFxRateSchema.safeParse({ ...body, source: "中".repeat(67) }).success,
  ).toBe(false);
  for (const lago_invoice_ids of [
    [],
    ["invoice", "invoice"],
    Array.from({ length: 21 }, (_, i) => String(i)),
  ])
    expect(
      rederiveFxSchema.safeParse({
        fx_rate_id: "fx-1",
        reason: "Approved correction",
        lago_invoice_ids,
      }).success,
    ).toBe(false);
});

it("supersedes with an explicit reason and reports the replacement and affected snapshots", async () => {
  mock.post.mockResolvedValue({
    superseded_rate_id: fxRate.id,
    replacement_rate: { ...fxRate, id: "fx-replacement", rate_decimal: "1.4" },
    affected_snapshot_invoice_ids: ["invoice-a"],
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <BillingFxRates />
    </QueryClientProvider>,
  );
  const panel = (await screen.findByText("Correct exchange rate")).closest(
    "details",
  )!;
  const user = userEvent.setup();
  await user.click(within(panel).getByText("Correct exchange rate"));
  await user.type(within(panel).getByLabelText("SGD per USD"), "1.4");
  await user.type(
    within(panel).getByLabelText("Correction reason"),
    "Finance correction",
  );
  await user.click(
    within(panel).getByRole("button", { name: "Review correction" }),
  );
  expect(mock.post).not.toHaveBeenCalled();
  await user.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() =>
    expect(mock.post).toHaveBeenCalledWith(
      "/admin/billing/fx-rates/fx-1/supersede",
      { rate_decimal: "1.4", reason: "Finance correction" },
    ),
  );
  expect(
    await screen.findByText(/Replacement rate ID: fx-replacement/),
  ).toBeInTheDocument();
  expect(
    screen.getByText(/Affected existing invoice snapshots: invoice-a/),
  ).toBeInTheDocument();
});

it("corrects only the explicitly named invoice summaries", async () => {
  mock.post.mockResolvedValue(["invoice-a", "invoice-b"]);
  render(
    <QueryClientProvider client={new QueryClient()}>
      <BillingFxRates />
    </QueryClientProvider>,
  );
  const panel = (
    await screen.findByText("Correct named invoice summaries")
  ).closest("details")!;
  const user = userEvent.setup();
  await user.click(within(panel).getByText("Correct named invoice summaries"));
  await user.type(
    within(panel).getByLabelText("Invoice IDs (comma-separated, up to 20)"),
    "invoice-a, invoice-b",
  );
  await user.type(
    within(panel).getByLabelText("Correction reason"),
    "Approved invoices",
  );
  await user.click(
    within(panel).getByRole("button", { name: "Review correction" }),
  );
  await user.click(screen.getByRole("button", { name: "Confirm changes" }));
  await waitFor(() =>
    expect(mock.post).toHaveBeenCalledWith(
      "/admin/billing/fx-snapshots/rederive",
      {
        fx_rate_id: "fx-1",
        reason: "Approved invoices",
        lago_invoice_ids: ["invoice-a", "invoice-b"],
      },
    ),
  );
  expect(
    await screen.findByText(
      /Corrected invoice summaries: invoice-a, invoice-b/,
    ),
  ).toBeInTheDocument();
});
