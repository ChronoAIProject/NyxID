import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { describe, expect, it, vi } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { useAccountPanel } from "@/hooks/use-account-panel";
import { withAccountPanelSearch } from "@/lib/assistant/account-panel-search";
import { billingSearchSchema } from "@/schemas/billing";
import {
  billingCatalog,
  billingRow,
  billingUsage,
  billingWallet,
} from "@/test/billing-fixture";
import { BillingPage } from "./billing";

const org = "22222222-2222-4222-8222-222222222222";
const query = <T,>(data: T) => ({
  data,
  isLoading: false,
  isSuccess: true,
  isError: false,
});

vi.mock("@/stores/auth-store", () => {
  const state = { user: { id: "11111111-1111-4111-8111-111111111111", capabilities: { billing_available: true } } };
  return {
    useAuthStore: Object.assign(
      (select: (value: typeof state) => unknown) => select(state),
      { getState: () => state },
    ),
  };
});
vi.mock("@/hooks/use-orgs", () => ({
  useOrgs: () => query([{ id: org, display_name: "Merchant organization", your_role: "admin" }]),
}));
vi.mock("@/hooks/use-billing", async (importOriginal) => ({
  ...await importOriginal<typeof import("@/hooks/use-billing")>(),
  useBillingWallet: () => query(billingWallet()),
  useBillingUsage: () => query(billingUsage([billingRow({ model: "Model A" })])),
  useProvisionBillingWallet: () => ({ isPending: false }),
  useTopUpBilling: () => ({ isPending: false }),
}));
vi.mock("@/hooks/use-credit-offers", () => ({ useCreditOffers: () => query(undefined) }));
vi.mock("@/hooks/use-billing-benefits", () => ({
  useBillingBenefits: () => query(undefined),
}));
vi.mock("@/hooks/use-keys", () => ({ useCatalog: () => query(billingCatalog) }));

function AssistantBillingRoute() {
  const account = useAccountPanel();
  return account.current.panel === "billing" ? (
    <>
      <button onClick={() => void account.close()}>Close Billing</button>
      <BillingPage presentation="panel" />
    </>
  ) : <p>Assistant without Billing</p>;
}

const surfaces = [
  {
    path: "/billing",
    search: "tab=usage&section=usage/explorer",
    groupParam: "usageGroup",
    periodParam: "period",
  },
  {
    path: "/assistant",
    search: "panel=billing&panelTab=usage&panelSection=usage/explorer&c=chat&mock=1",
    groupParam: "panelUsageGroup",
    periodParam: "panelPeriod",
  },
] as const;

async function renderUsage(url: string) {
  const root = createRootRoute();
  const billing = createRoute({
    getParentRoute: () => root,
    path: "/billing",
    validateSearch: billingSearchSchema.parse,
    component: BillingPage,
  });
  const assistant = createRoute({
    getParentRoute: () => root,
    path: "/assistant",
    validateSearch: withAccountPanelSearch((search) => ({ c: search.c })),
    component: AssistantBillingRoute,
  });
  const history = createMemoryHistory({ initialEntries: [url] });
  const router = createRouter({ routeTree: root.addChildren([billing, assistant]), history });
  const view = render(
    <TooltipProvider><RouterProvider router={router} /></TooltipProvider>,
  );
  await act(() => router.load());
  await screen.findByRole("combobox", { name: "Group by" });
  return { history, unmount: view.unmount };
}

const grouping = () => screen.getByRole("combobox", { name: "Group by" });

describe.each(surfaces)("Usage grouping on $path", ({ path, search, groupParam, periodParam }) => {
  it("restores Model from a direct link", async () => {
    await renderUsage(`${path}?${search}&${groupParam}=model`);
    expect(grouping()).toHaveTextContent("Model");
    expect(screen.getByText("Model A", { selector: ".expandable-name > strong" })).toBeVisible();
  });

  it("defaults to Service for an invalid URL value", async () => {
    await renderUsage(`${path}?${search}&${groupParam}=invalid`);
    expect(grouping()).toHaveTextContent("Service");
  });

  it("replaces the current entry and restores grouping on Back, Forward and reload", async () => {
    const user = userEvent.setup({ delay: null });
    const { history, unmount } = await renderUsage(`${path}?${search}`);
    const params = () => new URLSearchParams(history.location.search);

    await user.click(grouping());
    await user.click(screen.getByRole("option", { name: "Model" }));
    await waitFor(() => expect(params().get(groupParam)).toBe("model"));
    expect(history.length).toBe(1);

    await user.click(screen.getByRole("combobox", { name: "Time range" }));
    await user.click(screen.getByRole("option", { name: "Last 7 days" }));
    await waitFor(() => expect(params().get(periodParam)).toBe("7d"));
    expect(params().get(groupParam)).toBe("model");
    expect(history.length).toBe(2);

    await user.click(grouping());
    await user.click(screen.getByRole("option", { name: "Operation" }));
    await waitFor(() => expect(params().get(groupParam)).toBe("operation"));
    expect(history.length).toBe(2);
    await act(() => history.back());
    await waitFor(() => expect(grouping()).toHaveTextContent("Model"));
    await act(() => history.forward());
    await waitFor(() => expect(grouping()).toHaveTextContent("Operation"));

    if (path === "/assistant") {
      expect(params().get("c")).toBe("chat");
      expect(params().get("mock")).toBe("1");
    }
    const currentUrl = history.location.href;
    unmount();
    await renderUsage(currentUrl);
    expect(grouping()).toHaveTextContent("Operation");
  });

  it("clears grouping on owner selection while Back restores the prior owner's choice", async () => {
    const user = userEvent.setup({ delay: null });
    const { history } = await renderUsage(`${path}?${search}&${groupParam}=model`);
    expect(grouping()).toHaveTextContent("Model");
    await user.click(screen.getByRole("combobox", { name: "Billing owner" }));
    await user.click(screen.getByRole("option", { name: "Merchant organization" }));
    await waitFor(() => expect(grouping()).toHaveTextContent("Service"));
    expect(new URLSearchParams(history.location.search).has(groupParam)).toBe(false);
    await act(() => history.back());
    await waitFor(() => expect(grouping()).toHaveTextContent("Model"));
  });
});

it("drops panel grouping on close while retaining the assistant's search state", async () => {
  const user = userEvent.setup({ delay: null });
  const panel = surfaces[1];
  const { history } = await renderUsage(`${panel.path}?${panel.search}&panelUsageGroup=model`);
  expect(grouping()).toHaveTextContent("Model");
  await user.click(screen.getByRole("button", { name: "Close Billing" }));
  await screen.findByText("Assistant without Billing");
  expect(Object.fromEntries(new URLSearchParams(history.location.search))).toEqual({ c: "chat", mock: "1" });
});
