import { QueryClient, QueryClientProvider, focusManager, onlineManager } from "@tanstack/react-query";
import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { PropsWithChildren } from "react";
import { useBillingWallet, useTopUpBilling, useBillingUsage, useTopUpHistory } from "./use-billing";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { ApiError } from "@/lib/api-client";
import { billingReadiness, billingWallet, billingUsage } from "@/test/billing-fixture";
import { getAuthRevision } from "@/lib/auth-revision";

const { get, post } = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", async original => ({
  ...await original<typeof import("@/lib/api-client")>(), api: { get, post },
}));
let client: QueryClient;
function wrapper({ children }: PropsWithChildren) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}
const ready = (owner = "actor-a") => billingReadiness(billingWallet({ owner_id: owner, available: "0" }));
const pending = () => billingReadiness(null);
async function advance(ms = 1) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}
function actor(id: string | null) {
  useAuthStore.getState().setUser(id ? { id } as User : null);
}
beforeEach(() => {
  vi.useFakeTimers();
  client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  actor("actor-a");
  focusManager.setFocused(true);
  onlineManager.setOnline(true);
  get.mockReset();
  post.mockReset();
});
afterEach(() => {
  cleanup(); client.clear(); vi.useRealTimers(); focusManager.setFocused(undefined); onlineManager.setOnline(true);
});

it("shares one read-only ready-zero observation across consumers, and refreshes after payment invalidation", async () => {
  get.mockResolvedValue(ready());
  post.mockResolvedValue({ owner_id: "actor-a", amount_credits: 20, idempotency_key: "payment-test", checkout_url: "https://checkout.example.test/", status: "checkout_created", reused: false });
  const { result } = renderHook(() => ({ first: useBillingWallet(), second: useBillingWallet(), payment: useTopUpBilling() }), { wrapper });
  await advance();
  expect(get).toHaveBeenCalledTimes(1);
  expect(get).toHaveBeenCalledWith("/billing/wallet/readiness", expect.objectContaining({ signal: expect.any(AbortSignal), authorityGuard: expect.any(Function) }));
  expect(result.current.first.data?.available).toBe("0");
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(1);
  await act(() => result.current.payment.mutateAsync({ amount_credits: 20, idempotency_key: "payment-test" }));
  await advance();
  expect(get).toHaveBeenCalledTimes(2);
  expect(post).toHaveBeenCalledExactlyOnceWith("/billing/topup", { amount_credits: 20, idempotency_key: "payment-test" });
});

it("honors clamped server retry advice and stops as soon as pending becomes ready", async () => {
  get.mockResolvedValueOnce({ ...pending(), retry_after_seconds: 600 }).mockResolvedValue(ready());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  expect(result.current.data).toBeNull();
  await advance(59_000);
  expect(get).toHaveBeenCalledTimes(1);
  await advance(1_001);
  expect(result.current.readiness?.status).toBe("ready");
  await advance(600_000);
  expect(get).toHaveBeenCalledTimes(2);
  expect(post).not.toHaveBeenCalled();
});

it("exhausts a finite setup window across observers and keeps manual recovery", async () => {
  get.mockResolvedValue(pending());
  const { result, rerender } = renderHook(() => ({ first: useBillingWallet(), second: useBillingWallet() }), { wrapper });
  await advance(125_000);
  const calls = get.mock.calls.length;
  expect(calls).toBeGreaterThan(1);
  expect(calls).toBeLessThan(10);
  expect(result.current.first.automaticRefreshPaused).toBe(true);
  rerender();
  await advance(600_000);
  expect(get).toHaveBeenCalledTimes(calls);
  get.mockResolvedValue(ready());
  await act(async () => { await result.current.second.refetch(); });
  await advance();
  expect(result.current.first.data?.available).toBe("0");
  expect(result.current.first.automaticRefreshPaused).toBe(false);
});

it("preserves the setup deadline across same-account profile refreshes that advance the general auth revision", async () => {
  get.mockResolvedValue(pending());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(60_000);
  const authRevision = getAuthRevision();
  act(() => actor("actor-a"));
  expect(getAuthRevision()).toBeGreaterThan(authRevision);
  await advance(65_000);
  expect(result.current.automaticRefreshPaused).toBe(true);
  const calls = get.mock.calls.length;
  expect(calls).toBeLessThan(10);
  await advance(120_000);
  expect(get).toHaveBeenCalledTimes(calls);
});

it("keeps the ready balance cached across an ordinary same-account profile refresh", async () => {
  get.mockResolvedValue(ready());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  const wallet = result.current.data;
  const authRevision = getAuthRevision();
  act(() => actor("actor-a"));
  expect(getAuthRevision()).toBeGreaterThan(authRevision);
  await advance();
  expect(result.current.data).toBe(wallet);
  expect(result.current.isLoading).toBe(false);
  expect(get).toHaveBeenCalledTimes(1);
});

it("pauses while hidden/offline and begins bounded recovery on focus and reconnect", async () => {
  get.mockResolvedValue(pending());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  act(() => focusManager.setFocused(false));
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(1);
  act(() => focusManager.setFocused(true));
  await advance();
  expect(get).toHaveBeenCalledTimes(2);
  act(() => onlineManager.setOnline(false));
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(2);
  get.mockResolvedValue(ready());
  act(() => onlineManager.setOnline(true));
  await advance();
  expect(get).toHaveBeenCalledTimes(3);
  expect(result.current.readiness?.status).toBe("ready");
});

it.each([404, 405, 401, 403])("stops on HTTP %i without legacy fallback or provisioning", async status => {
  get.mockRejectedValue(new ApiError(status, { error: "unavailable", error_code: -1, message: "Unavailable" }));
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(600_000);
  expect(result.current.data).toBeUndefined();
  expect(get).toHaveBeenCalledTimes(1);
  expect(get.mock.calls.map(([path]) => path)).toEqual(["/billing/wallet/readiness"]);
  expect(post).not.toHaveBeenCalled();
});

it.each([
  { status: "disabled", reason: "billing_disabled", retryable: false, retry_after_seconds: null, wallet: null },
  { status: "not_eligible", reason: "account_ineligible", retryable: false, retry_after_seconds: null, wallet: null },
  { status: "failed", reason: "setup_failed", retryable: false, retry_after_seconds: null, wallet: null },
  { ...pending(), status: "future_status" },
])("stops automatic refresh for terminal or unknown observations: $status", async observation => {
  get.mockResolvedValue(observation);
  renderHook(() => useBillingWallet(), { wrapper });
  await advance(600_000);
  expect(get).toHaveBeenCalledTimes(1);
});

it("bounds transport failures and recovers a retryable provider observation", async () => {
  get.mockRejectedValueOnce(new TypeError("offline"))
    .mockResolvedValueOnce({ ...pending(), status: "failed", reason: "provider_unavailable" })
    .mockResolvedValue(ready());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(30_000);
  expect(result.current.readiness?.status).toBe("ready");
  expect(get).toHaveBeenCalledTimes(3);
});

it("ends a stalled read after 15 seconds and never extends the 120-second automatic budget", async () => {
  get.mockImplementation(() => new Promise(() => {}));
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(14_900);
  expect(result.current.isLoading).toBe(true);
  await advance(101);
  expect(result.current.isLoading).toBe(false);
  expect(result.current.isError).toBe(true);
  expect(get.mock.calls[0]![1].signal.aborted).toBe(true);
  await advance(120_000);
  expect(result.current.automaticRefreshPaused).toBe(true);
  const calls = get.mock.calls.length;
  expect(calls).toBeLessThan(10);
  await advance(600_000);
  expect(get).toHaveBeenCalledTimes(calls);
  get.mockResolvedValue(ready());
  await act(async () => { await result.current.refetch(); });
  await advance();
  expect(result.current.data?.available).toBe("0");
});

it("fences A → B → A with the auth revision and ignores the previous A session's late response", async () => {
  let finishOld: (value: unknown) => void = () => {};
  get.mockReturnValueOnce(new Promise(resolve => { finishOld = resolve; }))
    .mockReturnValueOnce(new Promise(() => {}))
    .mockResolvedValue(billingReadiness(billingWallet({ owner_id: "actor-a", available: "7" })));
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  const original = get.mock.calls[0]![1];
  act(() => actor("actor-b"));
  await advance();
  act(() => actor("actor-a"));
  await advance();
  expect(result.current.data?.available).toBe("7");
  expect(original.signal.aborted).toBe(true);
  expect(() => original.authorityGuard()).toThrow();
  await act(async () => finishOld(billingReadiness(billingWallet({ owner_id: "actor-a", available: "999" }))));
  expect(result.current.data?.available).toBe("7");
});

it("does not reuse the previous A session's ready balance while a new A read is pending", async () => {
  get.mockResolvedValueOnce(billingReadiness(billingWallet({ owner_id: "actor-a", available: "11" })))
    .mockImplementation(() => new Promise(() => {}));
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  expect(result.current.data?.available).toBe("11");
  act(() => actor("actor-b"));
  await advance();
  act(() => actor("actor-a"));
  await advance();
  expect(result.current.data).toBeUndefined();
  expect(result.current.isLoading).toBe(true);
  expect(get).toHaveBeenCalledTimes(3);
});

it("cancels old identity reads, rejects mismatched owners, and performs no read after logout", async () => {
  let finish: (value: unknown) => void = () => {};
  get.mockReturnValueOnce(new Promise(resolve => { finish = resolve; })).mockResolvedValue(ready("actor-b"));
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  const signal = get.mock.calls[0]![1].signal as AbortSignal;
  act(() => actor("actor-b"));
  await advance();
  expect(signal.aborted).toBe(true);
  await act(async () => finish(ready("actor-a")));
  expect(result.current.data?.owner_id).toBe("actor-b");
  get.mockResolvedValue(ready("actor-a"));
  await act(async () => { await result.current.refetch(); });
  await advance();
  expect(result.current.isError).toBe(true);
  expect(result.current.data).toBeUndefined();
  act(() => actor(null));
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(3);
  expect(result.current.data).toBeUndefined();
});

it("isolates usage and paginated history by actor even while the next identity is loading", async () => {
  get.mockImplementation((path: string) => Promise.resolve(path.startsWith("/billing/usage")
    ? { ...billingUsage([]), owner_id: "actor-a" } : { owner_id: "actor-a", topups: [], total: 7 }));
  const { result } = renderHook(() => ({ usage: useBillingUsage("7d"), history: useTopUpHistory() }), { wrapper });
  await advance();
  expect(result.current.history.data?.total).toBe(7);
  get.mockReturnValue(new Promise(() => {}));
  act(() => actor("actor-b"));
  await advance();
  expect(result.current.usage.data).toBeUndefined();
  expect(result.current.history.data).toBeUndefined();
});
