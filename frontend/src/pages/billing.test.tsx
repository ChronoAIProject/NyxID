import type { BillingSection } from "@/lib/billing-sections";
import { appI18n } from "@/i18n";
import { consumeBillingCheckoutReturn } from "@/lib/billing-checkout-return";
import { withAccountPanelSearch } from "@/lib/assistant/account-panel-search";
import { act, render, screen, within, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useSyncExternalStore } from "react";
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from "@tanstack/react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { billingSearchSchema, type BillingWalletReadiness } from "@/schemas/billing";
import { TooltipProvider } from "@/components/ui/tooltip";
import { ApiError } from "@/lib/api-client";
import {
  billingCatalog,
  billingRow as row,
  billingUsage as usage,
  billingWallet, billingReadiness,
  billingAgentUsage,
} from "@/test/billing-fixture";
import { BillingPage } from "./billing";

const mocks = vi.hoisted(() => ({
  offers: vi.fn(),
  profile: vi.fn(),
  updateProfile: vi.fn(),
  syncProfile: vi.fn(),
  orgs: vi.fn(),
  wallet: vi.fn(),
  usage: vi.fn(),
  history: vi.fn(),
  grants: vi.fn(),
  allowances: vi.fn(),
  catalog: vi.fn(),
  activity: vi.fn(),
  provision: vi.fn(),
  topup: vi.fn(),
  receipt: vi.fn(),
  portal: vi.fn(),
  benefits: vi.fn(),
  openExternal: vi.fn(),
}));
const ACTOR = "11111111-1111-4111-8111-111111111111";
const ORG = "22222222-2222-4222-8222-222222222222";
const MEMBER_ORG = "33333333-3333-4333-8333-333333333333";
vi.mock("@/hooks/use-orgs", () => ({ useOrgs: mocks.orgs }));
vi.mock("@/stores/auth-store", () => ({
  useAuthStore: Object.assign(
    (select: (state: { user: { id: string; capabilities: { billing_available: boolean } } }) => unknown) =>
      select({ user: { id: ACTOR, capabilities: { billing_available: true } } }),
    { getState: () => ({ user: { id: ACTOR } }) },
  ),
}));
vi.mock("@/hooks/use-billing", () => ({
  BILLING_INVOICES_PAGE_SIZE: 10,
  useBillingProfile: mocks.profile,
  useUpdateBillingProfile: () => ({ mutateAsync: mocks.updateProfile }),
  useSyncBillingProfile: () => ({ mutateAsync: mocks.syncProfile }),
  useCurrentBill: () => ({ isLoading: false, isError: false, data: undefined }),
  useBillingInvoices: () => ({
    isLoading: false,
    isError: false,
    data: { invoices: [], total: 0 },
  }),
  useBillingWallet: mocks.wallet,
  useBillingUsage: mocks.usage,
  useTopUpHistory: mocks.history,
  useProvisionBillingWallet: () => ({ mutateAsync: mocks.provision }),
  useTopUpBilling: () => ({ mutateAsync: mocks.topup }),
  openInvoiceReceipt: mocks.receipt,
  downloadUsageInvoice: mocks.receipt,
  openStripePurchaseDocument: vi.fn(),
  createStripePortal: mocks.portal,
}));
vi.mock("@/hooks/use-credit-offers", () => ({ useCreditOffers: mocks.offers }));
vi.mock("@/hooks/use-billing-benefits", () => ({
  useBillingBenefits: mocks.benefits,
}));
vi.mock("@/hooks/use-billing-credits", () => ({
  useActiveCreditGrants: mocks.grants,
  useCurrentAllowances: mocks.allowances,
}));
vi.mock("@/hooks/use-keys", () => ({ useCatalog: mocks.catalog }));
vi.mock("@/hooks/use-api-keys", () => ({ useApiKeysUsage: mocks.activity }));
vi.mock("@/lib/navigation", () => ({ openExternal: mocks.openExternal }));
const query = (data: unknown, error: unknown = null) => ({
  data,
  error,
  isLoading: false,
  isSuccess: !error,
  isFetching: false,
  isFetchedAfterMount: true,
  fetchStatus: "idle",
  isError: Boolean(error),
  refetch: vi.fn(),
  readiness: (data && typeof data === "object" && "plan_kind" in data ? { status: "ready", reason: null, retryable: false, retry_after_seconds: null, wallet: data } : undefined) as BillingWalletReadiness | undefined,
});
let user: ReturnType<typeof userEvent.setup>;
const PAGE_ROUTES = ["/billing", "/assistant"] as const;
let pageRoute: (typeof PAGE_ROUTES)[number] = "/billing";
let visitBilling: (section: BillingSection) => Promise<void>;

async function renderPage(url = "/billing?tab=usage", exploreGroups = true, from?: string) {
  if (pageRoute === "/assistant") {
    const old = new URL(url, "https://nyxid.test");
    const params = new URLSearchParams({
      panel: "billing",
      c: "chat",
      mock: "1",
    });
    for (const [key, value] of old.searchParams)
      params.set(`panel${key.charAt(0).toUpperCase()}${key.slice(1)}`, value);
    url = `/assistant?${params}`;
  }
  const root = createRootRoute();
  const route = createRoute({
    getParentRoute: () => root,
    path: pageRoute,
    validateSearch:
      pageRoute === "/billing"
        ? billingSearchSchema.parse
        : withAccountPanelSearch((search) => ({
            c: search.c,
            mock: search.mock,
          })),
    component: () =>
      pageRoute === "/billing" ? (
        <BillingPage />
      ) : (
        <BillingPage presentation="panel" />
      ),
  });
  const history = createMemoryHistory({ initialEntries: from ? [from, url] : [url] });
  const router = createRouter({
    routeTree: root.addChildren([route, createRoute({ getParentRoute: () => root, path: "/dashboard", component: () => <p>Before billing</p> })]),
    history,
  });
  render(
    <TooltipProvider>
      <RouterProvider router={router} />
    </TooltipProvider>,
  );
  await act(() => router.load());
  await screen.findByText("Billing owner");
  if (pageRoute === "/assistant")
    expect(router.state.location.search).toMatchObject({ c: "chat", mock: 1 });
  expect(history.location.pathname).toBe(pageRoute);
  visitBilling = async section => {
    const tab = section.split("/")[0] as "billing" | "usage";
    await act(() => router.navigate({ to: pageRoute, search: previous => ({ ...previous, ...(pageRoute === "/assistant" ? { panelTab: tab, panelSection: section.includes("/") ? section : undefined } : { tab, section: section.includes("/") ? section : undefined }) }), replace: true }));
  };
  if (exploreGroups && !new URL(url, "https://nyxid.test").searchParams.has(pageRoute === "/assistant" ? "panelAction" : "action") && new URL(url, "https://nyxid.test").searchParams.get(pageRoute === "/assistant" ? "panelTab" : "tab") === "usage") await visitBilling("usage/explorer");
  return { history, router };
}
async function select(label: string, option: string) {
  await user.click(screen.getByRole("combobox", { name: label }));
  await user.click(screen.getByRole("option", { name: option }));
}
function serviceFilter() {
  return screen.getByRole("button", { name: "Filter services" });
}
const picker = () => within(screen.getByRole("dialog"));
/** An option row; its name is the service followed by its slug line. */
const option = (name: string) =>
  picker().getByRole("checkbox", { name: new RegExp(`^${name}`) });
const servicesChip = (name?: string) =>
  screen.queryAllByRole("button", {
    name: name ? `Edit service filter: ${name}` : /^Edit service filter:/,
  })[0] ?? null;
async function selectServices(names: string[]) {
  for (const name of names) await user.click(option(name));
  await user.click(picker().getByRole("button", { name: "Done" }));
}
function servicesParam(history: { location: { search: string } }) {
  const raw = new URLSearchParams(history.location.search).get(
    pageRoute === "/assistant" ? "panelServices" : "services",
  );
  return raw === null ? undefined : (JSON.parse(raw) as string[]);
}
function twoServiceRows() {
  return [
    row(),
    row({
      service_slug: "free-service",
      quantity: 10,
      metric: "requests",
      estimated_credits_micros: 0,
      grant_credits_micros: 0,
      billable: false,
    }),
  ];
}
function usageReport(rows = twoServiceRows(), period = "30d", owner_id = ACTOR) {
  return { ...usage(rows), period, owner_id };
}
// A first visit has no data until the query resolves. Revisits read the cached report.
function mockUsagePeriods(initialPeriod: string, rows: ReturnType<typeof row>[]) {
  const pending = { ...query(undefined), isLoading: true, isFetching: true, isSuccess: false };
  const reports = new Map([[initialPeriod, query(usage(rows))]]);
  const listeners = new Set<() => void>();
  mocks.usage.mockImplementation((period: string) =>
    useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => { listeners.delete(listener); };
      },
      () => reports.get(period) ?? pending,
    ),
  );
  return (period: string) => act(() => {
    reports.set(period, query(usage(rows)));
    listeners.forEach((listener) => listener());
  });
}
beforeEach(() => {
  user = userEvent.setup({ delay: null });
  vi.resetAllMocks();
  mocks.offers.mockReturnValue(query({ enabled: false, items: [] }));
  mocks.benefits.mockReturnValue(
    query({
      summary: {
        unreserved: "0",
        held: "0",
        pending_activation: "0",
        pending_reclaim: "0",
        expired_awaiting_cleanup: "0",
        restricted: "0",
        generated_at: "2026-10-01T00:00:00Z",
      },
      grants: [],
      allowances: [],
      total_grants: 0,
      page: 1,
      per_page: 50,
    }),
  );
  mocks.profile.mockReturnValue(query({ owner_id: ACTOR, version: 0, customer_type: "individual", legal_name: null, registration_number: null, tax_id: null, address: null, source: "user_profile", updated_at: null, lago_sync_status: "not_provisioned", lago_synced_version: 0, lago_synced_at: null }));
  sessionStorage.clear();
  mocks.orgs.mockReturnValue(
    query([
      { id: ORG, display_name: "Merchant organization", your_role: "admin" },
      {
        id: MEMBER_ORG,
        display_name: "Member organization",
        your_role: "member",
      },
      {
        id: "44444444-4444-4444-8444-444444444444",
        display_name: "Viewer organization",
        your_role: "viewer",
      },
    ]),
  );
  mocks.wallet.mockReturnValue(
    query({ ...billingWallet(), lago_subscription_id: "subscription" }),
  );
  mocks.usage.mockReturnValue(query(usage()));
  mocks.history.mockReturnValue(query({ topups: [], total: 0 }));
  mocks.grants.mockReturnValue(query({ grants: [] }));
  mocks.allowances.mockReturnValue(query({ allowances: [] }));
  mocks.catalog.mockReturnValue(query(billingCatalog));
  mocks.activity.mockReturnValue(query([]));
});
describe.each([
  { language: "zh-CN", range: "时间范围", hours: "最近 24 小时", all: "全部时间", filter: "筛选服务", empty: "没有匹配的服务。", bill: "本期账单" },
  { language: "zh-TW", range: "時間範圍", hours: "最近 24 小時", all: "所有時間", filter: "篩選服務", empty: "沒有符合的服務。", bill: "本期帳單" },
])("personal billing in $language", ({ language, range, hours, all, filter, empty, bill }) => {
  beforeEach(() => { pageRoute = "/billing"; });
  afterEach(async () => { await appI18n.changeLanguage("en"); });

  it("shows all five localized usage ranges and retains the selected range across views", async () => {
    await renderPage("/billing?tab=usage", false);
    await act(() => appI18n.changeLanguage(language));
    const trigger = () => screen.getByRole("combobox", { name: range });
    expect(trigger()).toHaveTextContent("最近 30 天");
    await user.click(trigger());
    expect(screen.getAllByRole("option").map(option => option.textContent)).toEqual([
      hours, "最近 7 天", "最近 30 天", "最近 90 天", all,
    ]);
    await user.click(screen.getByRole("option", { name: "最近 7 天" }));
    await visitBilling("usage/explorer");
    expect(trigger()).toHaveTextContent("最近 7 天");
  });

  it("renders a complete localized sentence for an unmatched service search", async () => {
    await renderPage();
    await act(() => appI18n.changeLanguage(language));
    await user.click(screen.getByRole("button", { name: filter }));
    const search = picker().getByRole("textbox");
    await user.type(search, "no-such-service");
    expect(picker().getByText(empty)).toBeVisible();
    await user.clear(search);
    expect(picker().getAllByRole("checkbox").length).toBeGreaterThan(0);
  });

  it("opens the statement from its localized billing entry", async () => {
    await renderPage("/billing", false);
    await act(() => appI18n.changeLanguage(language));
    await user.click(screen.getByRole("button", { name: bill }));
    expect(screen.getByRole("heading", { name: bill })).toBeVisible();
  });
});

describe.each(PAGE_ROUTES)("BillingPage at %s", (route) => {
  beforeEach(() => {
    pageRoute = route;
  });
  it("pushes tabs and periods while drill-ins and parent Back replace", async () => {
    const { history } = await renderPage("/billing", false, "/dashboard");
    expect(history.length).toBe(2);
    await user.click(screen.getByRole("button", { name: /^Benefits & allowances/ }));
    expect(history.length).toBe(2);
    await user.click(screen.getByRole("button", { name: "Billing" }));
    expect(history.length).toBe(2);
    await user.click(screen.getByRole("button", { name: /^Benefits & allowances/ }));
    await user.click(screen.getByRole("tab", { name: "Usage" }));
    expect(history.length).toBe(3);
    await user.click(screen.getByRole("button", { name: "Usage charts" }));
    expect(history.length).toBe(3);
    await select("Time range", "Last 7 days");
    expect(history.length).toBe(4);
    await act(() => history.back());
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Time range" })).toHaveTextContent("Last 30 days"));
    await act(() => history.back());
    await waitFor(() => expect(screen.getByRole("tab", { name: "Billing" })).toHaveAttribute("data-state", "active"));
    expect(screen.getByRole("heading", { name: "Benefits & allowances" })).toBeVisible();
    await act(() => history.forward());
    await waitFor(() => expect(screen.getByRole("tab", { name: "Usage" })).toHaveAttribute("data-state", "active"));
    expect(screen.getByRole("heading", { name: "Usage charts" })).toBeVisible();
    await act(() => history.forward());
    await waitFor(() => expect(screen.getByRole("combobox", { name: "Time range" })).toHaveTextContent("Last 7 days"));
  });
  it("returns to the prior route after opening and replacing sections", async () => {
    const { history } = await renderPage("/billing", false, "/dashboard");
    await user.click(screen.getByRole("button", { name: /^Benefits & allowances/ }));
    expect(history.length).toBe(2);
    await act(() => history.back());
    expect(await screen.findByText("Before billing")).toBeVisible();
    await act(() => history.forward());
    expect(await screen.findByRole("heading", { name: "Benefits & allowances" })).toBeVisible();
  });
  it("links each claimable offer only on personal billing, without a claim action", async () => {
    const id = crypto.randomUUID();
    const item = { id, title: "Welcome credits", state: "claimable", amount: "1" };
    mocks.offers.mockReturnValue(query({ enabled: true, items: [
      item, { ...item, id: crypto.randomUUID(), title: "More credits" },
      { ...item, id: crypto.randomUUID(), state: "claimed", title: "Past credits" },
    ] }));
    await renderPage("/billing");
    expect(screen.getByRole("link", { name: /Welcome credits/ })).toHaveAttribute("href", `/credits/offers/${id}`);
    expect(screen.getByRole("link", { name: /More credits/ })).toBeVisible();
    expect(screen.queryByText("Past credits")).toBeNull();
    expect(screen.queryByRole("button", { name: "Claim" })).toBeNull();
    await user.click(screen.getByRole("combobox", { name: "Billing owner" }));
    await user.click(screen.getByRole("option", { name: "Merchant organization" }));
    await waitFor(() => expect(screen.queryByText("Welcome credits")).toBeNull());
  });

  it("selects only administered owners and scopes every view with URL history", async () => {
    const { history } = await renderPage("/billing");
    await user.click(screen.getByRole("combobox", { name: "Billing owner" }));
    expect(
      screen.queryByRole("option", { name: "Member organization" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("option", { name: "Viewer organization" }),
    ).not.toBeInTheDocument();
    await user.click(
      screen.getByRole("option", { name: "Merchant organization" }),
    );
    await waitFor(() => expect(mocks.wallet).toHaveBeenLastCalledWith(ORG));
    expect(mocks.usage).toHaveBeenLastCalledWith("30d", undefined, ORG, { revalidate: true });
    await visitBilling("billing/topup");
    expect(mocks.history).toHaveBeenLastCalledWith(1, 10, "30d", ORG);
    expect(mocks.benefits).toHaveBeenLastCalledWith(1, ORG);
    const key = route === "/assistant" ? "panelOwnerId" : "ownerId";
    expect(new URLSearchParams(history.location.search).get(key)).toContain(
      ORG,
    );
    await act(() => history.back());
    await waitFor(() =>
      expect(mocks.wallet).toHaveBeenLastCalledWith(undefined),
    );
    await act(() => history.forward());
    await waitFor(() => expect(mocks.wallet).toHaveBeenLastCalledWith(ORG));
  });
  it("refuses unauthorized org selection without falling back to a personal wallet", async () => {
    await renderPage(`/billing?ownerId=${MEMBER_ORG}`);
    expect(screen.getByRole("alert")).toHaveTextContent("only to its admins");
    expect(mocks.wallet).not.toHaveBeenCalled();
    expect(mocks.usage).not.toHaveBeenCalled();
  });
  it("opens personal billing on Stripe's return URL for the signed-in payer", async () => {
    await renderPage(`/billing?ownerId=${ACTOR}`);
    expect(screen.getByRole("combobox", { name: "Billing owner" })).toHaveTextContent("Personal");
    expect(mocks.wallet).toHaveBeenLastCalledWith(undefined);
    expect(mocks.history).not.toHaveBeenCalled();
    await visitBilling("billing/topup");
    expect(mocks.history).toHaveBeenLastCalledWith(1, 10, "30d", undefined);
  });
  it("returns Cancel, Escape and Close to the visible detail Add credits invoker", async () => {
    await renderPage("/billing?tab=billing&section=billing/topup", false);
    const invoker = await screen.findByRole("button", { name: "Add credits" });
    const registeredTrigger = document.querySelector('button[aria-haspopup="dialog"]');
    expect(registeredTrigger).not.toBe(invoker);
    expect(registeredTrigger).not.toBeVisible();
    for (const close of ["Cancel", "Escape", "Close"]) {
      await user.click(invoker);
      const modal = within(await screen.findByRole("dialog", { name: "Add credits" }));
      if (close === "Escape") await user.keyboard("{Escape}");
      else await user.click(modal.getByRole("button", { name: close }));
      await waitFor(() => expect(screen.queryByRole("dialog", { name: "Add credits" })).not.toBeInTheDocument());
      await waitFor(() => expect(invoker).toHaveFocus());
    }
    expect(mocks.topup).not.toHaveBeenCalled();
  });
  it("keeps the Stripe offer and owner-linked Portal in the top-up section", async () => {
    mocks.wallet.mockReturnValue(query({
      ...billingWallet(),
      lago_subscription_id: "subscription",
      stripe_funded: true,
      stripe_purchase_offer: { unit_amount_minor: 80, minimum_credits: 13, maximum_credits: 500 },
    }));
    mocks.portal.mockResolvedValue("https://billing.stripe.com/p/session-fixture");
    await renderPage(`/billing?ownerId=${ORG}`);
    expect(screen.queryByRole("button", { name: "Manage payment methods" })).not.toBeInTheDocument();
    await visitBilling("billing/topup");
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    expect(screen.getByText("25 credits · Subtotal: USD 20.00")).toBeVisible();
    expect(screen.queryByText(/Includes .* tax/)).not.toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.click(screen.getByRole("button", { name: "Manage payment methods" }));
    await waitFor(() => expect(mocks.portal).toHaveBeenCalledWith(ORG));
    expect(mocks.openExternal).toHaveBeenCalledWith("https://billing.stripe.com/p/session-fixture");
    expect(consumeBillingCheckoutReturn(ACTOR, {})).toEqual(
      route === "/assistant"
        ? { to: "/assistant", search: { panel: "billing", panelOwnerId: ORG } }
        : { to: "/billing", search: { ownerId: ORG } },
    );
  });
  it("requires explicit org provisioning and submits the selected owner", async () => {
    mocks.wallet.mockReturnValue(query(null));
    await renderPage(`/billing?ownerId=${ORG}`);
    expect(mocks.provision).not.toHaveBeenCalled();
    expect(screen.getByText(/No wallet provisioned\./)).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Provision Wallet" }));
    await waitFor(() =>
      expect(mocks.provision).toHaveBeenCalledWith({ owner_id: ORG }),
    );
  });
  it("repairs a missing subscription only by explicit setup", async () => {
    mocks.wallet.mockReturnValue(
      query({ ...billingWallet(), lago_subscription_id: null }),
    );
    await renderPage(`/billing?ownerId=${ORG}`);
    expect(
      screen.queryByRole("button", { name: "Add credits" }),
    ).not.toBeInTheDocument();
    expect(mocks.provision).not.toHaveBeenCalled();
    await user.click(
      screen.getByRole("button", { name: "Finish wallet setup" }),
    );
    await waitFor(() =>
      expect(mocks.provision).toHaveBeenCalledWith({ owner_id: ORG }),
    );
  });
  it("sends the org to checkout and restores the selected owner in the original shell", async () => {
    mocks.topup.mockResolvedValue({
      checkout_url: "https://pay.example/checkout",
    });
    await renderPage(`/billing?ownerId=${ORG}`);
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    await user.click(
      screen.getByRole("button", { name: "Continue to payment" }),
    );
    await waitFor(() =>
      expect(mocks.topup).toHaveBeenCalledWith(
        expect.objectContaining({ owner_id: ORG, amount_credits: 20 }),
      ),
    );
    expect(mocks.openExternal).toHaveBeenCalledWith(
      "https://pay.example/checkout",
    );
    expect(consumeBillingCheckoutReturn(ACTOR, {})).toEqual(
      route === "/assistant"
        ? { to: "/assistant", search: { panel: "billing", panelOwnerId: ORG } }
        : { to: "/billing", search: { ownerId: ORG } },
    );
  });
  it("keeps a failed checkout amount editable and submits the corrected quantity", async () => {
    mocks.topup.mockRejectedValueOnce(new Error("Minimum credit purchase is 10 credits"));
    mocks.topup.mockResolvedValue({ checkout_url: "https://pay.example/checkout" });
    await renderPage("/billing?tab=billing&action=topup");
    const input = await screen.findByRole("spinbutton", { name: "Or enter credits" });
    await user.clear(input);
    await user.type(input, "37");
    await user.click(screen.getByRole("button", { name: "Continue to payment" }));
    await waitFor(() => expect(mocks.topup).toHaveBeenCalledTimes(1));
    expect(input).toHaveValue(37);
    expect(input).toBeEnabled();
    expect(mocks.openExternal).not.toHaveBeenCalled();
    await user.click(screen.getByRole("button", { name: "US$50" }));
    await user.click(screen.getByRole("button", { name: "Continue to payment" }));
    await waitFor(() => expect(mocks.topup).toHaveBeenLastCalledWith(
      expect.objectContaining({ amount_credits: 50 }),
    ));
  });
  it("resumes an org top-up with the same checkout return context", async () => {
    mocks.history.mockReturnValue(
      query({
        total: 1,
        topups: [
          {
            id: "pending",
            status: "pending",
            amount_credits: 10,
            created_at: "2026-11-05T00:00:00Z",
            checkout_url: "https://pay.example/resume",
          },
        ],
      }),
    );
    await renderPage(`/billing?ownerId=${ORG}`);
    await visitBilling("billing/topup");
    await user.click(
      screen.getAllByRole("button", { name: "Resume payment" })[0]!,
    );
    expect(mocks.openExternal).toHaveBeenCalledWith(
      "https://pay.example/resume",
    );
    expect(consumeBillingCheckoutReturn(ACTOR, {})?.search).toEqual(
      route === "/assistant"
        ? { panel: "billing", panelOwnerId: ORG }
        : { ownerId: ORG },
    );
    expect(mocks.topup).not.toHaveBeenCalled();
  });
  it("closing an org checkout by changing owner cannot spend from the old wallet", async () => {
    await renderPage(`/billing?ownerId=${ORG}&action=topup`);
    await screen.findByRole("dialog");
    await user.keyboard("{Escape}");
    await select("Billing owner", "Personal");
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    mocks.topup.mockResolvedValue({
      checkout_url: "https://pay.example/personal",
    });
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    await user.click(
      screen.getByRole("button", { name: "Continue to payment" }),
    );
    await waitFor(() => expect(mocks.topup).toHaveBeenCalled());
    expect(mocks.topup.mock.calls[0]![0]).not.toHaveProperty("owner_id");
  });
  it("keeps usage overview concise and puts quantities, funding and tables on focused pages", async () => {
    const { history } = await renderPage("/billing?tab=usage", false);
    expect(screen.queryByRole("table")).not.toBeInTheDocument();
    expect(document.querySelector(".tab-usage-summary")).toBeVisible();
    expect(screen.queryByRole("region", { name: "Funding composition" })).not.toBeInTheDocument();
    await visitBilling("usage/charts");
    expect(screen.getByRole("combobox", { name: "Compare quantities by" })).toHaveTextContent("Service");
    expect(screen.getByRole("region", { name: "Funding composition" })).toBeVisible();
    await visitBilling("usage/explorer");
    expect(screen.getByText("Usage overview", { exact: true })).toBeVisible();
    expect(document.querySelector(".expandable-service > summary")).toBeVisible();
    expect(history.length).toBe(1);
  });
  it("keeps Output tokens and Agent on the first and repeat visits to another period", async () => {
    const resolve = mockUsagePeriods("30d", [
      row({ metric: "input_tokens" }),
      row({ metric: "output_tokens" }),
    ]);
    await renderPage("/billing?tab=usage&section=usage/charts", false);
    await user.click(screen.getByRole("button", { name: "Filter metrics" }));
    await user.click(option("input tokens"));
    await user.click(option("output tokens"));
    await user.click(picker().getByRole("button", { name: "Done" }));
    await select("Compare quantities by", "Agent");
    await select("Time range", "Last 90 days");
    expect(screen.queryByRole("combobox", { name: "Compare quantities by" })).toBeNull();
    resolve("90d");
    for (const next of ["Last 30 days", "Last 90 days"]) {
      expect(screen.getByRole("combobox", { name: "Compare quantities by" })).toHaveTextContent("Agent");
      expect(screen.getByRole("img", { name: /by agent.*output tokens/i })).toBeVisible();
      expect(screen.queryByRole("button", { name: "Remove metric: input tokens" })).toBeNull();
      await select("Time range", next);
    }
    expect(screen.getByRole("img", { name: /by agent.*output tokens/i })).toBeVisible();
  });
  it("keeps Model grouping and the service filter on first visits from seven days", async () => {
    const resolve = mockUsagePeriods("7d", [row({ model: "Model A" }), row({ service_slug: "free-service" })]);
    await renderPage("/billing?tab=usage&period=7d");
    await user.click(serviceFilter());
    await selectServices(["Example LLM"]);
    await select("Group by", "Model");
    for (const [label, period] of [["Last 30 days", "30d"], ["Last 90 days", "90d"]] as const) {
      await select("Time range", label);
      expect(screen.queryByRole("combobox", { name: "Group by" })).toBeNull();
      resolve(period);
      expect(screen.getByRole("combobox", { name: "Group by" })).toHaveTextContent("Model");
      expect(screen.getByText("Model A", { selector: ".expandable-name > strong" })).toBeVisible();
      expect(servicesChip("Example LLM")).toBeVisible();
      await select("Time range", "Last 7 days");
      expect(screen.getByRole("combobox", { name: "Group by" })).toHaveTextContent("Model");
    }
  });
  it("defaults to Billing and preserves the wallet and top-up history actions", async () => {
    await renderPage("/billing");
    expect(screen.getByRole("tab", { name: "Billing" })).toHaveAttribute(
      "data-state",
      "active",
    );
    expect(screen.getByTitle("95")).toBeVisible();
    expect(screen.queryByText("Usage overview")).not.toBeInTheDocument();
    await visitBilling("billing/benefits");
    expect(screen.getByText("100 credits")).toBeVisible();
    await visitBilling("billing/topup");
    expect(screen.getAllByText("Top-up history", { exact: true })).toHaveLength(1);
    expect(screen.getByText("Top-up history", { exact: true })).toBeVisible();
    await user.click(screen.getByRole("button", { name: "Add credits" }));
    expect(screen.getByRole("dialog")).toBeVisible();
  });
  it("explains volume summaries and keeps the service filter and allowance units intact", async () => {
    mocks.usage.mockReturnValue(query(usage([
      row({ model: "Folded model", detail_retained: false, summarized_for_volume: true, allowance_quantity: 1200, allowance_credits_micros: 1200 }),
      row({ model: "Recent model" }),
    ])));
    await renderPage("/billing?tab=usage", false);
    expect(screen.getByText(/Choose a shorter period to see more detail/)).toBeVisible();
    await user.click(serviceFilter());
    expect(picker().getAllByRole("checkbox")).toHaveLength(1);
    await selectServices(["Example LLM"]);
    await visitBilling("usage/explorer");
    await user.click(screen.getByText("All metrics & funding"));
    expect(within(screen.getByText("Funding breakdown").parentElement!).getByText("1,200")).toBeVisible();
    await select("Group by", "Model");
    expect(screen.queryByText("Summarized usage")).toBeNull();
    expect(screen.getByText("Folded model", { selector: ".expandable-name > strong" })).toBeVisible();
    expect(screen.getByText("Recent model", { selector: ".expandable-name > strong" })).toBeVisible();
    expect(screen.queryByText(/Older than 30 days/)).toBeNull();
    await select("Group by", "Agent");
    expect(screen.getByText("Summarized usage", { selector: ".expandable-name > strong" })).toBeVisible();
    await select("Group by", "Operation");
    expect(screen.getByText("Example LLM · Summarized usage", { selector: ".expandable-name > strong" })).toBeVisible();
  });
  it("preserves exact fractional funding and independent allowance quantities in disclosures", async () => {
    mocks.usage.mockReturnValue(
      query(
        usage([
          row({
            wallet_credits_micros: 240,
            grant_credits_micros: 1000,
            allowance_credits_micros: 1200,
            allowance_quantity: 1200,
          }),
        ]),
      ),
    );
    await renderPage();
    expect(
      screen.getAllByText("0.00244", { exact: false }).length,
    ).toBeGreaterThan(0);
    await visitBilling("usage/explorer");
    await user.click(screen.getByText("All metrics & funding"));
    const funding = screen.getByText("Funding breakdown").parentElement!;
    expect(within(funding).getByText("0.001 credits")).toBeVisible();
    expect(within(funding).getByText("0.0012 credits")).toBeVisible();
    expect(within(funding).getByText("0.00024 credits")).toBeVisible();
    expect(within(funding).getByText("1,200")).toBeVisible();
    await user.click(
      screen.getByText("Example LLM", {
        selector: ".expandable-name > strong",
      }),
    );
    expect(
      screen.queryByRole("tab", { name: /^Records/ }),
    ).not.toBeInTheDocument();
    const detail = document.querySelector(".detailed-usage")!;
    expect(
      within(detail as HTMLElement).getByRole("region", {
        name: "Funding composition",
      }),
    ).toHaveTextContent("0.00024 credits");
    expect(detail.querySelector(".usage-quantity-chart")).toBeVisible();
  });
  it("offers only used services and filters every summary, detail, and funding value", async () => {
    mocks.usage.mockReturnValue(query(usage(twoServiceRows())));
    const { history } = await renderPage();
    expect(
      screen.getByRole("combobox", { name: "Time range" }),
    ).toHaveTextContent("Last 30 days");
    expect(servicesChip()).toBeNull();
    await user.click(serviceFilter());
    expect(
      picker().getByText("Services with recorded usage in this period."),
    ).toBeVisible();
    expect(option("Free service")).toHaveTextContent("free-service");
    expect(
      picker().queryByRole("checkbox", { name: /^Unused service/ }),
    ).not.toBeInTheDocument();
    await selectServices(["Free service"]);
    expect(screen.queryByText("Example LLM")).not.toBeInTheDocument();
    expect(
      screen.getByText("Free", { exact: true, selector: ".usage-status" }),
    ).toBeVisible();
    expect(servicesChip()).toHaveTextContent("Service: Free service");
    expect(history.location.pathname).toBe(pageRoute);
    expect(servicesParam(history)).toEqual(["free-service"]);
    await act(() => history.back());
    await waitFor(() =>
      expect(
        screen.getByText("Example LLM", {
          selector: ".expandable-name > strong",
        }),
      ).toBeVisible(),
    );
  });
  it("selects several services and withholds global totals for any selection", async () => {
    mocks.usage.mockReturnValue(
      query(usage([...twoServiceRows(), row({ service_slug: "third" })])),
    );
    const { history } = await renderPage();
    const totals = () =>
      document
        .querySelector(".all-metrics")
        ?.textContent?.includes("Reported requests");
    expect(totals()).toBe(true);
    await user.click(serviceFilter());
    await selectServices(["Free service", "Example LLM"]);
    expect(servicesChip("Free service")).toHaveTextContent(
      "Service: Free service",
    );
    expect(servicesChip("Example LLM")).toHaveTextContent(
      "Service: Example LLM",
    );
    expect(serviceFilter()).toHaveTextContent("2 selected");
    expect(servicesParam(history)).toEqual(["free-service", "example-llm"]);
    expect(screen.queryByText("third")).not.toBeInTheDocument();
    expect(totals()).toBe(false);
  });
  it("updates service selection immediately and clears it with Clear and Done", async () => {
    mocks.usage.mockReturnValue(query(usage(twoServiceRows())));
    const { history } = await renderPage(
      `/billing?tab=usage&services=${encodeURIComponent('["free-service"]')}`,
    );
    await user.click(serviceFilter());
    await user.click(option("Example LLM"));
    await waitFor(() =>
      expect(servicesParam(history)).toEqual(["free-service", "example-llm"]),
    );
    expect(option("Example LLM")).toBeChecked();
    expect(
      picker().queryByRole("button", { name: "Apply" }),
    ).not.toBeInTheDocument();
    expect(
      picker().queryByRole("button", { name: "Cancel" }),
    ).not.toBeInTheDocument();
    await user.click(picker().getByRole("button", { name: "Done" }));
    expect(history.location.pathname).toBe(pageRoute);
    await user.click(serviceFilter());
    expect(option("Example LLM")).toBeChecked();
    await user.click(picker().getByRole("button", { name: "Clear" }));
    await waitFor(() => expect(servicesParam(history)).toBeUndefined());
    expect(option("Example LLM")).not.toBeChecked();
    await user.click(picker().getByRole("button", { name: "Done" }));
    expect(servicesChip()).toBeNull();
    expect(serviceFilter()).toHaveTextContent("All");
  });
  it("reopens the picker from a chip and removes one service without clearing others", async () => {
    mocks.usage.mockReturnValue(
      query(usage([...twoServiceRows(), row({ service_slug: "third" })])),
    );
    const { history } = await renderPage();
    await user.click(serviceFilter());
    await selectServices(["Free service", "Example LLM"]);
    await user.click(servicesChip("Free service")!);
    expect(option("Free service")).toBeChecked();
    expect(option("Example LLM")).toBeChecked();
    expect(option("third")).not.toBeChecked();
    await user.type(
      picker().getByRole("textbox", { name: "Search services" }),
      "third",
    );
    expect(picker().getAllByRole("checkbox")).toHaveLength(1);
    await user.click(option("third"));
    await waitFor(() =>
      expect(servicesParam(history)).toEqual([
        "free-service",
        "example-llm",
        "third",
      ]),
    );
    await user.click(picker().getByRole("button", { name: "Done" }));
    await user.click(
      screen.getByRole("button", { name: "Remove service: third" }),
    );
    await waitFor(() =>
      expect(servicesParam(history)).toEqual(["free-service", "example-llm"]),
    );
    expect(servicesChip("Free service")).toBeVisible();
    expect(servicesChip("Example LLM")).toBeVisible();
    await user.click(serviceFilter());
    expect(
      picker().getByRole("textbox", { name: "Search services" }),
    ).toHaveValue("");
    expect(option("third")).not.toBeChecked();
    await user.click(picker().getByRole("button", { name: "Done" }));
    await user.click(
      screen.getAllByRole("button", { name: "Clear filters" })[0]!,
    );
    await waitFor(() => expect(servicesParam(history)).toBeUndefined());
  });
  it.each([
    ["/billing?tab=usage&service=all", undefined],
    ["/billing?tab=usage&service=free-service", ["free-service"]],
    ["/billing?tab=usage&service=missing-service", undefined],
    [
      `/billing?tab=usage&service=free-service&services=${encodeURIComponent('["example-llm"]')}`,
      ["example-llm"],
    ],
  ])("migrates the legacy service param from %s", async (url, expected) => {
    mocks.usage.mockReturnValue(query(usageReport()));
    const { history } = await renderPage(url);
    await waitFor(() =>
      expect(history.location.search).not.toMatch(/(?:service|panelService)=/),
    );
    expect(servicesParam(history)).toEqual(expected);
  });
  it.each([
    { requested: ["example-llm", "gone"], matching: ["example-llm"] },
    { requested: ["gone"], matching: undefined },
  ])("reconciles $requested only after the current unfiltered report settles", async ({ requested, matching }) => {
    const active = usageReport();
    let state = { ...query(undefined), isLoading: true, isSuccess: false, fetchStatus: "fetching" };
    const listeners = new Set<() => void>();
    mocks.usage.mockImplementation(() => useSyncExternalStore(
      (listener) => {
        listeners.add(listener);
        return () => { listeners.delete(listener); };
      },
      () => state,
    ));
    const setReport = (report: typeof state) => act(() => {
      state = report;
      listeners.forEach(listener => listener());
    });
    const url = `/billing?tab=usage&period=30d&usageGroup=layer&section=usage/charts&services=${encodeURIComponent(JSON.stringify(requested))}`;
    const { history, router } = await renderPage(url, false, "/dashboard");
    expect(servicesParam(history)).toEqual(requested);
    const protectedStates = [
      { ...query(active), fetchStatus: "fetching" },
      { ...query(active), fetchStatus: "paused" },
      { ...query(active), isFetchedAfterMount: false },
      query(active, new Error("Usage fixture unavailable")),
      query(usageReport([], "30d")),
      query(usageReport([row()], "7d")),
      query(usageReport([row()], "30d", ORG)),
    ];
    for (const report of protectedStates) {
      setReport(report);
      expect(servicesParam(history)).toEqual(requested);
    }
    setReport(query(active));
    await waitFor(() => expect(servicesParam(history)).toEqual(matching));
    expect(servicesChip("gone")).not.toBeInTheDocument();
    expect(serviceFilter()).toHaveTextContent(matching ? "1 selected" : "All");
    expect(screen.getByRole("img", { name: /Example LLM/ })).toBeVisible();
    expect(history.length).toBe(2);
    expect(router.state.location.search).toMatchObject(pageRoute === "/billing"
      ? { usageGroup: "layer", section: "usage/charts", period: "30d" }
      : { panelUsageGroup: "layer", panelSection: "usage/charts", panelPeriod: "30d", c: "chat", mock: 1 });
    await act(() => history.back());
    expect(await screen.findByText("Before billing")).toBeVisible();
    await act(() => history.forward());
    expect(await screen.findByText("Billing owner")).toBeVisible();
    expect(servicesParam(history)).toEqual(matching);
  });
  it("keeps a service and Requests through an empty period while keeping history independent", async () => {
    mocks.usage.mockImplementation((period) =>
      query(usageReport(period === "24h" ? [] : twoServiceRows(), period)),
    );
    const { history } = await renderPage("/billing?tab=usage&period=90d&section=usage/charts", false);
    await user.click(serviceFilter());
    await selectServices(["Free service"]);
    await user.click(screen.getByRole("button", { name: "Filter metrics" }));
    await user.click(picker().getByRole("button", { name: "Clear" }));
    await user.click(option("requests"));
    await user.click(picker().getByRole("button", { name: "Done" }));
    await select("Time range", "Last 24 hours");
    expect(screen.getByText("No usage in this period.")).toBeVisible();
    expect(servicesParam(history)).toEqual(["free-service"]);
    await select("Time range", "Last 90 days");
    expect(servicesParam(history)).toEqual(["free-service"]);
    expect(servicesChip("Free service")).toBeVisible();
    await user.click(serviceFilter());
    expect(option("Free service")).toBeChecked();
    expect(option("Example LLM")).not.toBeChecked();
    await user.click(picker().getByRole("button", { name: "Done" }));
    expect(screen.getByRole("img", { name: /by service.*Free service: requests 10/i })).toBeVisible();
    await user.click(screen.getByRole("tab", { name: "Billing" }));
    await visitBilling("billing/topup");
    expect(
      screen.getByRole("combobox", { name: "Top-up history period" }),
    ).toHaveTextContent("Last 30 days");
  });
  it("clears the service filter when switching billing owners", async () => {
    mocks.usage.mockImplementation((period, _bucket, ownerId) =>
      query(usageReport(ownerId ? [row()] : twoServiceRows(), period, ownerId)),
    );
    const { history, router } = await renderPage(
      `/billing?tab=usage&usageGroup=model&services=${encodeURIComponent('["free-service"]')}`,
      false,
    );
    expect(servicesParam(history)).toEqual(["free-service"]);
    await select("Billing owner", "Merchant organization");
    await waitFor(() => expect(servicesParam(history)).toBeUndefined());
    expect(router.state.location.search).toMatchObject(pageRoute === "/assistant"
      ? { panelOwnerId: ORG, c: "chat", mock: 1 }
      : { ownerId: ORG });
    expect(new URLSearchParams(history.location.search).has(
      pageRoute === "/assistant" ? "panelUsageGroup" : "usageGroup",
    )).toBe(false);
    await act(() => history.back());
    await waitFor(() => expect(servicesParam(history)).toEqual(["free-service"]));
  });
  it("does not replay a consumed checkout after leaving and returning to the shell", async () => {
    const { history, router } = await renderPage("/billing?tab=billing&action=topup", false, "/dashboard");
    expect(await screen.findByRole("dialog", { name: "Add credits" })).toBeVisible();
    await waitFor(() => expect(history.location.search).not.toMatch(/(?:action|panelAction)=/));
    expect(history.length).toBe(2);
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await act(() => router.navigate({ to: "/dashboard" }));
    await act(() => history.back());
    expect(await screen.findByText("Billing owner")).toBeVisible();
    expect(history.location.search).not.toMatch(/(?:action|panelAction)=/);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await act(() => history.forward());
    expect(await screen.findByText("Before billing")).toBeVisible();
    await act(() => history.back());
    expect(await screen.findByText("Billing owner")).toBeVisible();
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
  it("opens Add credits once from action=topup and clears the param", async () => {
    const { history } = await renderPage("/billing?tab=billing&action=topup");
    expect(await screen.findByRole("dialog")).toBeVisible();
    await waitFor(() =>
      expect(history.location.search).not.toMatch(/(?:action|panelAction)=/),
    );
    await user.click(screen.getByRole("button", { name: "Cancel" }));
    await waitFor(() =>
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
    );
    await act(() => history.back());
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
  it.each([
    "/billing?tab=billing&service=all&action=topup",
    "/billing?tab=billing&service=free-service&action=topup",
  ])(
    "keeps the top-up deep link through filter cleanup when usage settles before the wallet (%s)",
    async (url) => {
      let wallet: ReturnType<typeof query> = {
        ...query(null),
        readiness: billingReadiness(null),
      };
      const listeners = new Set<() => void>();
      mocks.wallet.mockImplementation(() =>
        useSyncExternalStore(
          (listener) => {
            listeners.add(listener);
            return () => listeners.delete(listener);
          },
          () => wallet,
        ),
      );
      const { history } = await renderPage(url);
      // Legacy service syntax is migrated before the wallet is ready.
      await waitFor(() =>
        expect(history.location.search).not.toMatch(
          /(?:service|panelService)=/,
        ),
      );
      expect(history.location.search).toContain(
        pageRoute === "/assistant" ? "panelAction=topup" : "action=topup",
      );
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
      // ...and the wallet arrives later: Add credits opens exactly once.
      act(() => {
        wallet = query(billingWallet());
        listeners.forEach((listener) => listener());
      });
      expect(
        await screen.findByRole("dialog", { name: "Add credits" }),
      ).toBeVisible();
      await waitFor(() =>
        expect(history.location.search).not.toMatch(/(?:action|panelAction)=/),
      );
      await user.click(screen.getByRole("button", { name: "Cancel" }));
      await waitFor(() =>
        expect(screen.queryByRole("dialog")).not.toBeInTheDocument(),
      );
      await act(() => history.back());
      expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    },
  );
  it("never replays a pending top-up link after the user navigates away, including on Back", async () => {
    let wallet: ReturnType<typeof query> = {
      ...query(undefined),
      isLoading: true,
      isSuccess: false,
    };
    const listeners = new Set<() => void>();
    mocks.wallet.mockImplementation(() =>
      useSyncExternalStore(
        (listener) => {
          listeners.add(listener);
          return () => listeners.delete(listener);
        },
        () => wallet,
      ),
    );
    const { history } = await renderPage("/billing?tab=billing&action=topup");
    // The user picks Usage while the wallet is still loading.
    await user.click(screen.getByRole("tab", { name: "Usage" }));
    await waitFor(() =>
      expect(history.location.search).toContain(
        pageRoute === "/assistant" ? "panelTab=usage" : "tab=usage",
      ),
    );
    expect(history.location.pathname).toBe(pageRoute);
    expect(history.location.search).not.toMatch(/(?:action|panelAction)=/);
    act(() => {
      wallet = query(billingWallet());
      listeners.forEach((listener) => listener());
    });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    // Back lands on the original entry, whose pending action was consumed.
    await act(() => history.back());
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "Billing" })).toHaveAttribute(
        "data-state",
        "active",
      ),
    );
    expect(history.location.pathname).toBe(pageRoute);
    expect(history.location.search).not.toMatch(/(?:action|panelAction)=/);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await act(() => history.forward());
    await waitFor(() => expect(screen.getByRole("tab", { name: "Usage" })).toHaveAttribute("data-state", "active"));
    expect(history.location.search).not.toMatch(/(?:action|panelAction)=/);
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
    await act(() => history.back());
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
  it("lands on the Billing tab without a dialog when top-up is impossible", async () => {
    mocks.usage.mockReturnValue(
      query({
        ...usage(),
        billing: { ...usage().billing, charging_enabled: false },
      }),
    );
    const { history } = await renderPage("/billing?tab=usage&action=topup");
    await waitFor(() =>
      expect(history.location.search).not.toMatch(/(?:action|panelAction)=/),
    );
    expect(screen.getByRole("tab", { name: "Billing" })).toHaveAttribute(
      "data-state",
      "active",
    );
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  });
  it("includes voice and dictation charges and audio quantities in Usage settings", async () => {
    mocks.usage.mockReturnValue(
      query(
        usage([
          row({
            metric: "voice_seconds",
            model: "gpt-live-1",
            quantity: 60,
            estimated_credits_micros: 600_000,
            wallet_credits_micros: 600_000,
            grant_credits_micros: 0,
          }),
          row({
            metric: "voice_seconds",
            model: "gpt-live-transcribe",
            quantity: 12,
            estimated_credits_micros: 120_000,
            wallet_credits_micros: 120_000,
            grant_credits_micros: 0,
          }),
        ]),
      ),
    );
    await renderPage();
    await visitBilling("usage");
    const spend = screen.getByRole("heading", { name: "Spend" }).parentElement!;
    expect(
      within(spend).getByText("0.72", { selector: "strong", exact: false }),
    ).toBeVisible();
    await visitBilling("usage/explorer");
    await user.click(screen.getByText("All metrics & funding"));
    const quantities = screen.getByRole("heading", {
      name: "Requests & other units",
    }).parentElement!;
    expect(
      within(quantities).getByText("voice seconds").parentElement,
    ).toHaveTextContent("72");
  });
  it("does not turn missing costs into zero or count free records as pending", async () => {
    mocks.usage.mockReturnValue(
      query(
        usage([
          row({ estimated_credits_micros: null }),
          row(),
          row({
            billable: false,
            lago_acked: false,
            estimated_credits_micros: 0,
            wallet_credits_micros: 0,
            grant_credits_micros: 0,
            allowance_credits_micros: 0,
          }),
        ]),
      ),
    );
    await renderPage();
    await visitBilling("usage");
    const spend = screen.getByRole("heading", { name: "Spend" }).parentElement!;
    expect(
      within(spend).getByText("≥ 0.00244", { exact: false }),
    ).toBeVisible();
    expect(
      within(spend).getByText(
        "Estimated usage cost · lower bound, 1 record unpriced",
      ),
    ).toBeVisible();
    expect(within(spend).queryByText("Unavailable")).not.toBeInTheDocument();
    await visitBilling("usage/explorer");
    expect(
      screen.getByText("≥ 0.00244", { selector: ".row-credit", exact: false }),
    ).toBeVisible();
    expect(
      screen.getAllByText(
        /^1 charged record was metered under a price that is no longer available, so its gross, wallet and allowance costs cannot be estimated\. Amounts marked ≥ are lower bounds\./,
      ).length,
    ).toBeGreaterThan(0);
    await user.click(
      screen.getByText("Example LLM", {
        selector: ".expandable-name > strong",
      }),
    );
    expect(
      screen.queryByRole("tab", { name: /^Records/ }),
    ).not.toBeInTheDocument();
    const detail = document.querySelector(".detailed-usage")!;
    expect(detail.querySelector(".funding-visual")).toHaveTextContent(
      "Some funding values are unavailable.",
    );
    expect(screen.getByText("Includes free usage")).toBeVisible();
    expect(
      screen.getByText("Acknowledged", { selector: ".usage-status" }),
    ).toBeVisible();
    expect(
      within(document.querySelector('[data-grouped-detail]:not([hidden])[aria-label="Usage explorer"]') as HTMLElement).queryByText(
        "Pending",
        { exact: true },
      ),
    ).not.toBeInTheDocument();
  });
  it("switches the optional breakdown between services, models, and agents and searches its groups", async () => {
    mocks.usage.mockReturnValue(
      query(
        usage([
          row({
            model: "Model A",
            api_key_id: "agent-a",
            api_key_name: "Research agent",
            estimated_credits: "0.000000000012",
            wallet_credits: "0.000000000012",
            grant_credits: "0",
            allowance_credits: "0",
          }),
          row({
            model: "Model B",
            api_key_id: "agent-b",
            api_key_name: "Writing agent",
            estimated_credits: "0.000000000003",
            wallet_credits: "0.000000000003",
            grant_credits: "0",
            allowance_credits: "0",
          }),
        ]),
      ),
    );
    await renderPage();
    await select("Group by", "Model");
    expect(
      screen.getByText("Model A", { selector: ".expandable-name > strong" }),
    ).toBeVisible();
    expect(
      screen.getByText("Model B", { selector: ".expandable-name > strong" }),
    ).toBeVisible();
    await select("Group by", "Agent");
    await user.type(
      screen.getByRole("textbox", { name: "Search usage groups" }),
      "Research",
    );
    expect(
      screen.getByText("Research agent", {
        selector: ".expandable-name > strong",
      }),
    ).toBeVisible();
    expect(screen.queryByText("Writing agent")).not.toBeInTheDocument();
  });
  it("shows daily request and error lines and selects one agent independently of billing filters", async () => {
    mocks.activity.mockReturnValue(
      query([
        billingAgentUsage(),
        billingAgentUsage({
          api_key_id: "writer",
          api_key_name: "Writing agent",
        }),
      ]),
    );
    await renderPage();
    await visitBilling("billing/activity");
    expect(screen.getByText("Daily personal agent requests across all services. Open Usage to filter by service.")).toBeVisible();
    expect(
      screen.getByRole("img", {
        name: "Daily activity: 58 requests and 4 errors across 7 UTC days",
      }),
    ).toBeVisible();
    await select("Activity agent", "Writing agent");
    expect(
      screen.getByRole("img", {
        name: "Daily activity: 29 requests and 2 errors across 7 UTC days",
      }),
    ).toBeVisible();
    await select("Activity time range", "Last 30 days");
    expect(mocks.activity).toHaveBeenLastCalledWith(30);
    await user.click(screen.getByText("View daily values"));
    const table = screen.getByRole("table", {
      name: "Agent activity per UTC day",
    });
    expect(within(table).getAllByRole("row")).toHaveLength(8);
    expect(within(table).getAllByRole("row")[3]).toHaveTextContent(
      "2026-10-0381",
    );
  });
  it("shows the spend as unavailable when no charged record is priced", async () => {
    mocks.usage.mockReturnValue(
      query(
        usage([
          row({ estimated_credits_micros: null }),
          // A free row's zero cost must not make the charged total known.
          row({
            service_slug: "free-service",
            billable: false,
            lago_acked: false,
            estimated_credits_micros: 0,
            wallet_credits_micros: 0,
            grant_credits_micros: 0,
            allowance_credits_micros: 0,
          }),
        ]),
      ),
    );
    await renderPage();
    await visitBilling("usage");
    const spend = screen.getByRole("heading", { name: "Spend" }).parentElement!;
    expect(spend.querySelector("strong")).toHaveTextContent(
      "Unavailable credits",
    );
    expect(within(spend).getByText("Estimated usage cost")).toBeVisible();
    expect(within(spend).queryByText(/lower bound/)).not.toBeInTheDocument();
  });
  it("shows usage and history errors as retryable failures instead of empty results", async () => {
    mocks.usage.mockReturnValue(query(undefined, new Error("Usage failed")));
    mocks.history.mockReturnValue(
      query(undefined, new Error("History failed")),
    );
    await renderPage();
    expect(screen.getByText("Usage failed")).toBeVisible();
    expect(
      screen.queryByText("No usage in this period."),
    ).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "Retry" }));
    expect(mocks.usage().refetch).toHaveBeenCalled();
    await visitBilling("billing/topup");
    expect(screen.getByText("Failed to load top-up history.")).toBeVisible();
    expect(screen.queryByText("No top-ups yet.")).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Add credits" })).toBeEnabled();
  });
  it("shows a single inline sync refusal without navigation or duplicate error toast", async () => {
    const { toast } = await import("sonner");
    const errorToast = vi.spyOn(toast, "error");
    mocks.topup.mockRejectedValue(new ApiError(409, { error: "billing_profile_sync_pending", error_code: 11309, message: "Sync pending" }));
    await renderPage("/billing?tab=billing&action=topup");
    await user.click(screen.getByRole("button", { name: "Continue to payment" }));
    expect(mocks.topup).toHaveBeenCalledOnce();
    expect(mocks.openExternal).not.toHaveBeenCalled();
    expect(screen.getByRole("alert")).toHaveTextContent("Retry syncing before continuing");
    expect(mocks.profile().refetch).toHaveBeenCalledOnce();
    expect(errorToast).not.toHaveBeenCalled();
    errorToast.mockRestore();
  });
  it("directs invoice edits to canonical details beside payment-method management", async () => {
    mocks.wallet.mockReturnValue(query(billingWallet({ stripe_funded: true, stripe_purchase_offer: { unit_amount_minor: 100, minimum_credits: 10, maximum_credits: 10000 } })));
    await renderPage("/billing");
    await visitBilling("billing/topup");
    expect(screen.getByRole("button", { name: "Manage payment methods" })).toBeEnabled();
    expect(screen.getByText("Billing & invoice details")).toBeVisible();
    expect(screen.getByText(/For company, address and tax details, use Billing & invoice details below/)).toBeVisible();
    expect(screen.queryByRole("button", { name: "Manage billing details" })).not.toBeInTheDocument();
  });
  it("does not offer personal provisioning after an unavailable read", async () => {
    mocks.wallet.mockReturnValue(
      query(
        undefined,
        new ApiError(503, {
          error: "billing",
          error_code: 11301,
          message: "No wallet",
        }),
      ),
    );
    await renderPage("/billing");
    expect(screen.queryByRole("button", { name: "Provision Wallet" })).not.toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Check again" })).toBeVisible();
    expect(mocks.provision).not.toHaveBeenCalled();
  });
});
