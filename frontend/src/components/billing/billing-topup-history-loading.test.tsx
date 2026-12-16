import "@/i18n";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";
import { BillingTopUpHistory } from "./billing-topup-history";

const { get } = vi.hoisted(() => ({ get: vi.fn() }));
const actor = { user: { id: "billing-history-owner" } };
vi.mock("@/lib/api-client", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/lib/api-client")>(),
  api: { get },
}));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: Object.assign(
    (selector: (state: typeof actor) => unknown) => selector(actor),
    { getState: () => actor, subscribe: vi.fn(() => () => {}) },
  ),
}));

function deferred<T>() {
  let resolve: (value: T) => void = () => {};
  let reject: (reason: Error) => void = () => {};
  const promise = new Promise<T>((accept, refuse) => {
    resolve = accept;
    reject = refuse;
  });
  return { promise, resolve, reject };
}

function history(amount?: number, page = 1) {
  return {
    owner_id: actor.user.id,
    page,
    total: amount === undefined ? 0 : 12,
    topups: amount === undefined ? [] : [{
      id: `topup-${amount}`,
      amount_credits: amount,
      status: "paid",
      receipt_available: false,
      created_at: "2026-11-19T00:00:00Z",
    }],
  };
}

function fixture(presentation: "page" | "panel") {
  const client = new QueryClient();
  const view = render(
    <QueryClientProvider client={client}>
      <BillingTopUpHistory presentation={presentation} />
      <button type="button">After history</button>
    </QueryClientProvider>,
  );
  const period = screen.getByRole("combobox", { name: "Top-up history period" });
  const results = () => view.container.querySelector("[aria-busy]");
  return { period, results };
}

beforeEach(() => { get.mockReset(); });

it("keeps the selector usable during initial loading, failure and retry", async () => {
  const first = deferred<ReturnType<typeof history>>();
  const retry = deferred<ReturnType<typeof history>>();
  get.mockReturnValueOnce(first.promise).mockReturnValueOnce(retry.promise);
  const { period, results } = fixture("panel");
  const assertBusy = () => {
    expect(results()).toHaveAttribute("aria-busy", "true");
    expect(results()).not.toContainElement(period);
    expect(period).toBeEnabled();
    expect(screen.queryByText("No top-ups yet.")).not.toBeInTheDocument();
  };
  assertBusy();
  await act(() => { first.reject(new Error("History unavailable")); });
  expect(await screen.findByText("Failed to load top-up history.")).toBeVisible();
  expect(results()).toHaveAttribute("aria-busy", "false");
  await userEvent.click(screen.getByRole("button", { name: "Retry" }));
  assertBusy();
  await act(() => { retry.resolve(history()); });
  expect((await screen.findAllByText("No top-ups yet.")).length).toBeGreaterThan(0);
  expect(results()).toHaveAttribute("aria-busy", "false");
  expect(screen.getByRole("combobox")).toBe(period);
});

it("marks an uncached period busy on page one and preserves focus and response isolation", async () => {
  const oldPage = deferred<ReturnType<typeof history>>();
  const newPeriod = deferred<ReturnType<typeof history>>();
  get.mockResolvedValueOnce(history(123))
    .mockReturnValueOnce(oldPage.promise)
    .mockReturnValueOnce(newPeriod.promise);
  const { period, results } = fixture("page");
  const user = userEvent.setup();
  await user.click(await screen.findByRole("button", { name: "Next" }));
  expect(get).toHaveBeenLastCalledWith("/billing/topups?page=2&per_page=10&period=30d", expect.anything());

  period.focus();
  await user.keyboard("{Enter}{End}");
  await waitFor(() => expect(screen.getByRole("option", { name: "All time" })).toHaveFocus());
  await user.keyboard("{Enter}");
  await waitFor(() => expect(get).toHaveBeenLastCalledWith("/billing/topups?page=1&per_page=10&period=all", expect.anything()));
  await waitFor(() => expect(period).toHaveFocus());
  expect(results()).toHaveAttribute("aria-busy", "true");
  expect(results()).not.toContainElement(period);
  expect(period).toBeEnabled();
  await user.tab();
  const after = screen.getByRole("button", { name: "After history" });
  expect(after).toHaveFocus();

  await act(() => { oldPage.resolve(history(456, 2)); });
  expect(results()).toHaveAttribute("aria-busy", "true");
  expect(screen.queryByText("456")).not.toBeInTheDocument();
  await act(() => { newPeriod.resolve(history(789)); });
  expect(await screen.findByRole("cell", { name: "789" })).toBeVisible();
  expect(results()).toHaveAttribute("aria-busy", "false");
  expect(screen.getByRole("button", { name: "Previous" })).toBeDisabled();
  expect(after).toHaveFocus();
});
