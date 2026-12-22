import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { billingReadiness, billingUsage } from "@/test/billing-fixture";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, renderHook, waitFor } from "@testing-library/react";
import type { PropsWithChildren } from "react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  billingUsagePath,
  billingOwnerPath,
  useTopUpHistory,
  useBillingUsage,
  useBillingWallet,
  useProvisionBillingWallet,
  useTopUpBilling,
} from "./use-billing";

const { mockGet, mockPost, mockPut, mockFetch } = vi.hoisted(() => ({
  mockGet: vi.fn(),
  mockPost: vi.fn(),
  mockPut: vi.fn(),
  mockFetch: vi.fn(),
}));

vi.mock("@/lib/api-client", async importOriginal => ({
  ...await importOriginal<typeof import("@/lib/api-client")>(),
  api: { get: mockGet, post: mockPost, put: mockPut },
  apiFetch: mockFetch,
}));

function wrapperFactory(queryClient = new QueryClient({
  defaultOptions: {
    queries: { retry: false },
  },
})) {
  return ({ children }: PropsWithChildren) => (
    <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  );
}

beforeEach(() => {
  vi.clearAllMocks();
  useAuthStore.setState({ user: { id: "owner-1" } as User });
});

describe("billingUsagePath", () => {
  it("targets only the read-only billing usage endpoint", () => {
    expect(billingUsagePath()).toBe("/billing/usage");
    expect(billingUsagePath("7d")).toBe("/billing/usage?period=7d");
    expect(billingUsagePath("7d", "day", "org")).toBe("/billing/usage?period=7d&bucket=day&owner_id=org");
    expect(billingOwnerPath("/billing/bill", "org")).toBe("/billing/bill?owner_id=org");
  });
});

describe("useBillingUsage", () => {
  it("revalidates cached periods and ignores a late response from the previous period", async () => {
    const client = new QueryClient({
      defaultOptions: { queries: { retry: false, staleTime: 60_000 } },
    });
    const wrapper = wrapperFactory(client);
    const report = (period: string) => ({ ...billingUsage(), owner_id: "owner-1", period });
    mockGet.mockResolvedValueOnce(report("7d")).mockResolvedValueOnce(report("30d"));
    const cached = renderHook(() => useBillingUsage("7d"), { wrapper });
    await waitFor(() => expect(cached.result.current.isSuccess).toBe(true));
    cached.unmount();
    const other = renderHook(() => useBillingUsage("30d"), { wrapper });
    await waitFor(() => expect(other.result.current.isSuccess).toBe(true));
    other.unmount();

    let resolveWeek!: (data: ReturnType<typeof report>) => void;
    let resolveMonth!: (data: ReturnType<typeof report>) => void;
    mockGet
      .mockImplementationOnce(() => new Promise(resolve => { resolveWeek = resolve; }))
      .mockImplementationOnce(() => new Promise(resolve => { resolveMonth = resolve; }));
    const { result, rerender } = renderHook(
      ({ period }: { period: "7d" | "30d" }) => useBillingUsage(period, undefined, undefined, { revalidate: true }),
      { wrapper, initialProps: { period: "7d" } },
    );
    expect(result.current.data?.period).toBe("7d");
    expect(result.current.fetchStatus).toBe("fetching");
    expect(result.current.isFetchedAfterMount).toBe(false);
    rerender({ period: "30d" });
    expect(result.current.data?.period).toBe("30d");
    expect(result.current.fetchStatus).toBe("fetching");
    expect(result.current.isFetchedAfterMount).toBe(false);
    await act(async () => resolveWeek(report("7d")));
    expect(result.current.data?.period).toBe("30d");
    expect(result.current.fetchStatus).toBe("fetching");
    await act(async () => resolveMonth(report("30d")));
    await waitFor(() => expect(result.current.fetchStatus).toBe("idle"));
    expect(result.current.isFetchedAfterMount).toBe(true);
  });

  it("fetches and validates read-only billing usage", async () => {
    mockGet.mockResolvedValue({
      owner_id: "owner-1",
      period: "7d",
      rows: [],
      totals: {
        quantity: 0,
        requests: 0,
        bytes: 0,
        events: 0,
        estimated_credits_micros: 2440,
        wallet_credits_micros: 0,
        grant_credits_micros: 2440,
        allowance_credits_micros: 0,
        allowance_quantity: 0,
      },
      billing: {
        charging_enabled: false,
        lago_configured: false,
        source: "usage_meter",
        rates_are_approximate: true,
      },
    });

    const { result } = renderHook(() => useBillingUsage("7d"), {
      wrapper: wrapperFactory(),
    });

    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    expect(mockGet).toHaveBeenCalledWith("/billing/usage?period=7d", expect.objectContaining({ authorityGuard: expect.any(Function) }));
    expect(result.current.data?.billing.charging_enabled).toBe(false);
    expect(result.current.data?.totals.estimated_credits_micros).toBe(2440);
    expect(result.current.data?.totals.wallet_credits_micros).toBe(0);
    expect(result.current.data?.totals.grant_credits_micros).toBe(2440);
  });

  it("rejects wallet or top-up-shaped payloads", async () => {
    mockGet.mockResolvedValue({
      owner_id: "owner-1",
      period: "7d",
      rows: [],
      totals: {
        quantity: 0,
        requests: 0,
        bytes: 0,
        events: 0,
      },
      billing: {
        charging_enabled: true,
        lago_configured: true,
        source: "lago_wallet",
        rates_are_approximate: false,
      },
    });

    const { result } = renderHook(() => useBillingUsage("7d"), {
      wrapper: wrapperFactory(),
    });

    await waitFor(() => expect(result.current.isError).toBe(true));
  });
});

describe("billing wallet hooks", () => {
  const wallet = {
    owner_id: "owner-1",
    plan_kind: "prepaid",
    collection_state: "good",
    balance_credits: 100,
    reserved_credits: 10,
    pending_lago_debits: 5,
    pending_topup_expiry_credits: 0,
    available_credits: 85,
    available_with_overdraft_credits: 85,
    has_payment_instrument: false,
    overdraft_cap_credits: 0,
    suspended: false,
    lago_customer_id: "customer-1",
    lago_subscription_id: "subscription-1",
    lago_wallet_id: "wallet-1",
    balance_synced_at: "2026-06-26T00:00:00Z",
    created_at: "2026-06-26T00:00:00Z",
    updated_at: "2026-06-26T00:00:00Z",
    created: false,
  };

  it("separates personal and org wallet caches, including null before explicit setup", async () => {
    mockGet.mockImplementation((path: string) => Promise.resolve(path.includes("owner_id=") ? null : billingReadiness(wallet as Parameters<typeof billingReadiness>[0])));
    mockPost.mockResolvedValue({ ...wallet, owner_id: "org", created: true });
    const { result } = renderHook(() => ({
      personal: useBillingWallet(), org: useBillingWallet("org"), provision: useProvisionBillingWallet(),
    }), { wrapper: wrapperFactory() });
    await waitFor(() => expect(result.current.org.isSuccess && result.current.personal.isSuccess).toBe(true));
    expect(result.current.org.data).toBeNull();
    expect(result.current.personal.data?.owner_id).toBe("owner-1");
    result.current.provision.mutate({ owner_id: "org" });
    await waitFor(() => expect(result.current.org.data?.owner_id).toBe("org"));
    expect(result.current.personal.data?.owner_id).toBe("owner-1");
    expect(mockGet).toHaveBeenCalledWith("/billing/wallet?owner_id=org", expect.objectContaining({ authorityGuard: expect.any(Function) }));
    expect(mockPost).toHaveBeenCalledWith("/billing/wallet", { owner_id: "org" });
  });

  it("refuses a legacy server's personal wallet response on an org query", async () => {
    mockGet.mockResolvedValue(wallet);
    const { result } = renderHook(() => useBillingWallet("org"), { wrapper: wrapperFactory() });
    await waitFor(() => expect(result.current.isError).toBe(true));
    expect(result.current.data).toBeUndefined();
  });

  it("never displays the previous owner's top-up history while switching owners", async () => {
    mockGet.mockImplementation((path: string) => path.includes("owner_id=org-b")
      ? new Promise(() => {})
      : Promise.resolve({ owner_id: "org-a", topups: [], total: 7 }));
    const { result, rerender } = renderHook(({ owner }) => useTopUpHistory(1, 10, "all", owner), {
      initialProps: { owner: "org-a" }, wrapper: wrapperFactory(),
    });
    await waitFor(() => expect(result.current.data?.total).toBe(7));
    rerender({ owner: "org-b" });
    expect(result.current.data).toBeUndefined();
    expect(mockGet).toHaveBeenCalledWith("/billing/topups?page=1&per_page=10&period=all&owner_id=org-b", expect.objectContaining({ authorityGuard: expect.any(Function) }));
  });

  it("fetches and validates the billing wallet", async () => {
    mockGet.mockResolvedValue(billingReadiness(wallet as Parameters<typeof billingReadiness>[0]));

    const { result } = renderHook(() => useBillingWallet(), {
      wrapper: wrapperFactory(),
    });

    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    expect(mockGet).toHaveBeenCalledWith("/billing/wallet/readiness", expect.objectContaining({ signal: expect.any(AbortSignal), authorityGuard: expect.any(Function) }));
    expect(result.current.data?.available_credits).toBe(85);
  });

  it("provisions the billing wallet with the server-owned endpoint", async () => {
    mockPost.mockResolvedValue({ ...wallet, created: true });

    const { result } = renderHook(() => useProvisionBillingWallet(), {
      wrapper: wrapperFactory(),
    });

    result.current.mutate({});
    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    expect(mockPost).toHaveBeenCalledWith("/billing/wallet", {});
    expect(result.current.data?.created).toBe(true);
  });

  it("creates a top-up checkout", async () => {
    mockPost.mockResolvedValue({
      owner_id: "owner-1",
      amount_credits: 50,
      idempotency_key: "topup-12345678",
      checkout_url: "https://checkout.example.com/session",
      payment_provider: "stripe",
      lago_wallet_transaction_id: "txn-1",
      lago_invoice_id: "invoice-1",
      status: "checkout_created",
      reused: false,
    });

    const { result } = renderHook(() => useTopUpBilling(), {
      wrapper: wrapperFactory(),
    });

    result.current.mutate({
      amount_credits: 50,
      idempotency_key: "topup-12345678",
    });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    expect(mockPost).toHaveBeenCalledWith("/billing/topup", {
      amount_credits: 50,
      idempotency_key: "topup-12345678",
    });
    expect(result.current.data?.checkout_url).toBe("https://checkout.example.com/session");
  });
});

describe("bill queries", () => {
  it("fetches the personal bill and paginated subscription invoices", async () => {
    const { useCurrentBill, useBillingInvoices } =
      await import("./use-billing");
    const { currentBill, usageInvoices } =
      await import("@/test/billing-bill-fixture");
    mockGet.mockImplementation((path: string) =>
      Promise.resolve(
        path.startsWith("/billing/invoices") ? usageInvoices : currentBill,
      ),
    );
    const { result } = renderHook(
      () => ({ bill: useCurrentBill(), invoices: useBillingInvoices(2) }),
      { wrapper: wrapperFactory() },
    );
    await waitFor(() =>
      expect(
        result.current.bill.isSuccess && result.current.invoices.isSuccess,
      ).toBe(true),
    );
    expect(mockGet).toHaveBeenCalledWith("/billing/bill", expect.objectContaining({ authorityGuard: expect.any(Function) }));
    expect(mockGet).toHaveBeenCalledWith(
      "/billing/invoices?page=2&per_page=10", expect.objectContaining({ authorityGuard: expect.any(Function) }),
    );
  });
  it("respects the rollout gate", async () => {
    const { useCurrentBill, useBillingInvoices } =
      await import("./use-billing");
    renderHook(
      () => ({
        bill: useCurrentBill(false),
        invoices: useBillingInvoices(1, false),
      }),
      { wrapper: wrapperFactory() },
    );
    expect(mockGet).not.toHaveBeenCalled();
  });
});

describe("profile transport", () => {
  const owner = "11111111-1111-4111-8111-111111111111";
  const profile = { owner_id: owner, version: 1, customer_type: "company", legal_name: "Acme", registration_number: "UEN", tax_id: null, address: null, source: "user_profile", updated_at: "2026-12-02T00:00:00Z", lago_sync_status: "pending_retry", lago_synced_version: 0, lago_synced_at: null };
  it("scopes GET, replacement PUT and bodyless sync Retry to the owner and updates only its cache", async () => {
    const { useBillingProfile, useUpdateBillingProfile, useSyncBillingProfile } = await import("./use-billing");
    mockGet.mockImplementation((path: string) => Promise.resolve({ ...profile, owner_id: path.includes("owner_id=") ? owner : "22222222-2222-4222-8222-222222222222" }));
    mockPut.mockResolvedValue(profile);
    mockPost.mockResolvedValue({ ...profile, lago_sync_status: "synced", lago_synced_version: 1 });
    const { result } = renderHook(() => ({ selected: useBillingProfile(owner), personal: useBillingProfile(), update: useUpdateBillingProfile(owner), sync: useSyncBillingProfile(owner) }), { wrapper: wrapperFactory() });
    await waitFor(() => expect(result.current.selected.isSuccess && result.current.personal.isSuccess).toBe(true));
    const body = { customer_type: "company" as const, legal_name: "Acme", registration_number: "UEN", tax_id: null, address: null };
    await result.current.update.mutateAsync(body);
    await result.current.sync.mutateAsync();
    await waitFor(() => expect(result.current.selected.data?.lago_sync_status).toBe("synced"));
    expect(result.current.personal.data?.lago_sync_status).toBe("pending_retry");
    expect(mockPut).toHaveBeenCalledWith(`/billing/profile?owner_id=${owner}`, body);
    expect(mockPost).toHaveBeenCalledWith(`/billing/profile/sync?owner_id=${owner}`);
    expect(mockPost.mock.calls[0]).toHaveLength(1);
    expect(result.current.selected.data?.version).toBe(1);
  });
  it("refuses another owner's profile and does not expose cached details when switching owners", async () => {
    const { useBillingProfile } = await import("./use-billing");
    mockGet.mockResolvedValue(profile);
    const { result, rerender } = renderHook(({ id }) => useBillingProfile(id), { initialProps: { id: owner }, wrapper: wrapperFactory() });
    await waitFor(() => expect(result.current.isSuccess).toBe(true));
    rerender({ id: "33333333-3333-4333-8333-333333333333" });
    expect(result.current.data).toBeUndefined();
    await waitFor(() => expect(result.current.isError).toBe(true));
  });
});

describe("invoice PDF download", () => {
  it("downloads authenticated bytes with an anchor instead of opening an async popup", async () => {
    const { downloadUsageInvoice } = await import("./use-billing");
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    const create = vi.spyOn(URL, "createObjectURL").mockReturnValue("blob:test");
    const open = vi.spyOn(window, "open");
    mockFetch.mockResolvedValue(new Response("%PDF-1.7", { headers: { "Content-Type": "application/pdf" } }));
    expect(await downloadUsageInvoice("invoice/id", "org")).toBeUndefined();
    expect(mockFetch).toHaveBeenCalledWith("/billing/invoices/invoice%2Fid/pdf?owner_id=org");
    expect(click).toHaveBeenCalledOnce();
    expect(create).toHaveBeenCalledOnce();
    expect(open).not.toHaveBeenCalled();
    vi.restoreAllMocks();
  });
  it("propagates every PDF failure for inline handling without opting into funding prompts", async () => {
    const { downloadUsageInvoice } = await import("./use-billing");
    const { ApiError, apiFetch } = await vi.importActual<typeof import("@/lib/api-client")>("@/lib/api-client");
    const { useCreditsDenialStore } = await import("@/stores/credits-denial-store");
    const notify = vi.spyOn(useCreditsDenialStore.getState(), "notify");
    // Exercise the authenticated transport too, including its ordinary 401
    // identity confirmation. PDF requests must not supply creditsDenial.
    mockFetch.mockImplementation(apiFetch);
    try {
      for (const [status, error] of [[404, "not_found"], [503, "invoice_pdf_unavailable"], [503, "oauth_authority_unavailable"], [500, "internal"], [401, "unauthorized"], [403, "forbidden"], [402, "billing_not_configured"], [402, "insufficient_credits"]] as const) {
        vi.stubGlobal("fetch", vi.fn(async (url: string) => url.includes("/users/me")
          ? new Response("{}", { status: 200 })
          : new Response(JSON.stringify({ error, error_code: error === "invoice_pdf_unavailable" ? 11310 : 11300, message: "PDF read failed" }), { status, headers: { "Content-Type": "application/json" } })));
        await expect(downloadUsageInvoice("invoice", "org")).rejects.toBeInstanceOf(ApiError);
        expect(mockFetch).toHaveBeenLastCalledWith("/billing/invoices/invoice/pdf?owner_id=org");
      }
      expect(mockGet).not.toHaveBeenCalled();
      expect(mockPost).not.toHaveBeenCalled();
      expect(notify).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
      vi.restoreAllMocks();
      mockFetch.mockReset();
    }
  });
});


it("does not regress a newer cached profile on a late save acknowledgment", async () => {
  const { useBillingProfile, useUpdateBillingProfile } = await import("./use-billing");
  const owner = "11111111-1111-4111-8111-111111111111";
  const profile = { owner_id: owner, version: 3, customer_type: "individual", legal_name: "New saved name", registration_number: null, tax_id: null, address: null, source: "user_profile", updated_at: null, lago_sync_status: "synced", lago_synced_version: 3, lago_synced_at: null };
  mockGet.mockResolvedValue(profile);
  mockPut.mockResolvedValue({ ...profile, version: 2, lago_synced_version: 2, legal_name: "Stale response" });
  const { result } = renderHook(() => ({ query: useBillingProfile(owner), update: useUpdateBillingProfile(owner) }), { wrapper: wrapperFactory() });
  await waitFor(() => expect(result.current.query.isSuccess).toBe(true));
  await result.current.update.mutateAsync({ customer_type: "individual", legal_name: "Old submitted name", registration_number: null, tax_id: null, address: null });
  expect(result.current.query.data?.version).toBe(3);
  expect(result.current.query.data?.legal_name).toBe("New saved name");
});


it("resets the editor from a newer cached profile after a stale save acknowledgment", async () => {
  const { useBillingProfileEditor } = await import("@/components/billing/billing-profile-fields");
  const profile = { owner_id: "11111111-1111-4111-8111-111111111111", version: 1, customer_type: "individual", legal_name: "Initial name", registration_number: null, tax_id: null, address: null, source: "user_profile", updated_at: null, lago_sync_status: "synced", lago_synced_version: 1, lago_synced_at: null };
  mockGet.mockResolvedValue(profile);
  let acknowledge: (value: unknown) => void = () => {};
  mockPut.mockReturnValue(new Promise(resolve => { acknowledge = resolve; }));
  const { result } = renderHook(() => useBillingProfileEditor(), { wrapper: wrapperFactory() });
  await waitFor(() => expect(result.current.form.getValues("legal_name")).toBe("Initial name"));
  act(() => result.current.form.setValue("legal_name", "Submitted name"));
  let saving: ReturnType<typeof result.current.save>;
  await act(async () => { saving = result.current.save(); await Promise.resolve(); });
  mockGet.mockResolvedValue({ ...profile, version: 3, lago_synced_version: 3, legal_name: "Newer saved name" });
  await act(async () => { await result.current.query.refetch(); });
  expect(result.current.form.getValues("legal_name")).toBe("Submitted name");
  await act(async () => {
    acknowledge({ ...profile, version: 2, lago_synced_version: 2, legal_name: "Stale acknowledgment" });
    await saving!;
  });
  expect(result.current.query.data?.version).toBe(3);
  expect(result.current.form.getValues("legal_name")).toBe("Newer saved name");
  expect(result.current.form.formState.isDirty).toBe(false);
});
