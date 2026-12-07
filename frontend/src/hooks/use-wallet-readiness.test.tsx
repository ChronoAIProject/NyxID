import { QueryClient, QueryClientProvider, focusManager, onlineManager } from "@tanstack/react-query";
import "@/i18n";
import { act, cleanup, fireEvent, render, renderHook, screen } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type { PropsWithChildren } from "react";
import { useBillingWallet, useTopUpBilling, useBillingUsage, useTopUpHistory } from "./use-billing";
import { useAuthStore } from "@/stores/auth-store";
import type { User } from "@/types/api";
import { ApiError } from "@/lib/api-client";
import { billingReadiness, billingWallet, billingUsage } from "@/test/billing-fixture";
import { getAuthRevision } from "@/lib/auth-revision";
import { WalletReadinessNotice } from "@/components/billing/billing-wallet-card";

const { get, post } = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("@/lib/api-client", async original => ({
  ...await original<typeof import("@/lib/api-client")>(), api: { get, post },
}));
let client: QueryClient;
function wrapper({ children }: PropsWithChildren) {
  return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
}
function Notice({ capture }: { capture: (wallet: ReturnType<typeof useBillingWallet>) => void }) {
  const wallet = useBillingWallet();
  capture(wallet);
  return <WalletReadinessNotice readiness={wallet.readiness} error={wallet.error}
    automaticRefreshPaused={wallet.automaticRefreshPaused} onRetry={() => void wallet.refetch()} />;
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
  // Production mounts the app's client before any Billing surface subscribes.
  client.mount();
  get.mockReset();
  post.mockReset();
});
afterEach(() => {
  cleanup(); client.clear(); client.unmount(); vi.useRealTimers(); focusManager.setFocused(undefined); onlineManager.setOnline(true);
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
  expect(result.current.first.error).toBeNull();
  rerender();
  await advance(600_000);
  expect(get).toHaveBeenCalledTimes(calls);
  get.mockResolvedValue(ready());
  await act(async () => { await result.current.second.refetch(); });
  await advance();
  expect(result.current.first.data?.available).toBe("0");
  expect(result.current.first.automaticRefreshPaused).toBe(false);
});

it.each(["provisioning", "failed"] as const)("renders paused %s setup through the real hook and recovers with Check again", async status => {
  get.mockResolvedValue(status === "provisioning" ? pending() : { ...pending(), status, reason: "provider_unavailable" });
  let current!: ReturnType<typeof useBillingWallet>;
  render(<Notice capture={wallet => { current = wallet; }} />, { wrapper });
  await advance(125_000);
  expect(current.automaticRefreshPaused).toBe(true);
  expect(current.error).toBeNull();
  expect(current.isSuccess).toBe(true);
  expect(screen.getByRole("status")).toHaveTextContent("Wallet setup is still pending. Automatic checks are paused; check again to refresh.");
  expect(screen.queryByText(/Check your connection/)).not.toBeInTheDocument();
  const calls = get.mock.calls.length;
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(calls);
  get.mockResolvedValue(ready());
  fireEvent.click(screen.getByRole("button", { name: "Check again" }));
  await advance();
  expect(current.data?.available).toBe("0");
  expect(current.error).toBeNull();
  expect(current.automaticRefreshPaused).toBe(false);
  expect(screen.queryByRole("status")).not.toBeInTheDocument();
  expect(get).toHaveBeenCalledTimes(calls + 1);
});

it.each([
  new TypeError("Network unavailable"),
  new ApiError(503, { error: "unavailable", error_code: -1, message: "Unavailable" }),
])("retains a real transport/provider error after the automatic budget expires: %s", async error => {
  get.mockRejectedValue(error);
  let current!: ReturnType<typeof useBillingWallet>;
  render(<Notice capture={wallet => { current = wallet; }} />, { wrapper });
  await advance(125_000);
  expect(current.error).toBe(error);
  expect(current.automaticRefreshPaused).toBe(true);
  expect(screen.getByRole("status")).toHaveTextContent("Wallet information could not be loaded. Check your connection and try again.");
  expect(screen.getByRole("button", { name: "Check again" })).toBeVisible();
  const calls = get.mock.calls.length;
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(calls);
});

it("aborts an in-flight read at budget expiry and retains the prior pending observation without a fake error", async () => {
  get.mockResolvedValue(pending());
  let current!: ReturnType<typeof useBillingWallet>;
  render(<Notice capture={wallet => { current = wallet; }} />, { wrapper });
  await advance(115_000);
  get.mockImplementation(() => new Promise(() => {}));
  act(() => { void client.invalidateQueries({ queryKey: ["billing", "wallet"] }); });
  await advance();
  const signal = get.mock.lastCall![1].signal as AbortSignal;
  expect(current.isFetching).toBe(true);
  await advance(6_000);
  expect(signal.aborted).toBe(true);
  expect(current.isFetching).toBe(false);
  expect(current.error).toBeNull();
  expect(current.readiness?.status).toBe("provisioning");
  expect(current.automaticRefreshPaused).toBe(true);
  expect(screen.getByRole("status")).toHaveTextContent("Automatic checks are paused");
});

it.each(["pending", 503, 404] as const)("starts a new activation on the same cached query after all observers leave: %s", async initial => {
  if (initial === "pending") get.mockResolvedValue(pending());
  else get.mockRejectedValue(new ApiError(initial, { error: "unavailable", error_code: -1, message: "Unavailable" }));
  const first = renderHook(() => useBillingWallet(), { wrapper });
  await advance(10_000);
  const cached = client.getQueryCache().getAll().find(query => query.queryKey.includes("readiness"));
  first.unmount();
  const calls = get.mock.calls.length;
  await advance(140_000);
  expect(get).toHaveBeenCalledTimes(calls);
  get.mockResolvedValue(ready());
  const second = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  expect(client.getQueryCache().getAll().find(query => query.queryKey.includes("readiness"))).toBe(cached);
  expect(get).toHaveBeenCalledTimes(calls + 1);
  expect(second.result.current.readiness?.status).toBe("ready");
  expect(second.result.current.error).toBeNull();
});

it("keeps one activation and recovery handler when the first observer leaves", async () => {
  get.mockResolvedValue(pending());
  const first = renderHook(() => useBillingWallet(), { wrapper });
  await advance(30_000);
  const calls = get.mock.calls.length;
  const second = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  expect(get).toHaveBeenCalledTimes(calls);
  first.unmount();
  await advance(95_000);
  expect(second.result.current.automaticRefreshPaused).toBe(true);
  expect(second.result.current.error).toBeNull();
  const beforeFocus = get.mock.calls.length;
  get.mockResolvedValue(ready());
  act(() => { focusManager.setFocused(false); focusManager.setFocused(true); });
  await advance();
  expect(get).toHaveBeenCalledTimes(beforeFocus + 1);
  expect(second.result.current.data?.available).toBe("0");
});

it("gives cached pending re-entry a fresh finite window", async () => {
  get.mockResolvedValue(pending());
  const first = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  first.unmount();
  await advance(150_000);
  const calls = get.mock.calls.length;
  const second = renderHook(() => useBillingWallet(), { wrapper });
  await advance();
  expect(get).toHaveBeenCalledTimes(calls + 1);
  expect(second.result.current.automaticRefreshPaused).toBe(false);
  await advance(119_000);
  expect(second.result.current.automaticRefreshPaused).toBe(false);
  await advance(2_000);
  expect(second.result.current.automaticRefreshPaused).toBe(true);
  expect(second.result.current.error).toBeNull();
  const exhaustedCalls = get.mock.calls.length;
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(exhaustedCalls);
});

it.each(["focus", "reconnect"] as const)("keeps %s recovery bounded when setup is still pending", async event => {
  get.mockResolvedValue(pending());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(150_000);
  expect(result.current.automaticRefreshPaused).toBe(true);
  act(() => {
    if (event === "focus") { focusManager.setFocused(false); focusManager.setFocused(true); }
    else { onlineManager.setOnline(false); onlineManager.setOnline(true); }
  });
  await advance();
  expect(result.current.automaticRefreshPaused).toBe(false);
  await advance(119_000);
  expect(result.current.automaticRefreshPaused).toBe(false);
  await advance(2_000);
  expect(result.current.automaticRefreshPaused).toBe(true);
  expect(result.current.error).toBeNull();
  const calls = get.mock.calls.length;
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(calls);
});

it.each(["focus", "reconnect"] as const)("refreshes ready wallet balances once on %s", async event => {
  get.mockResolvedValue(ready());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(150_000);
  expect(get).toHaveBeenCalledTimes(1);
  get.mockResolvedValue(billingReadiness(billingWallet({ owner_id: "actor-a", available: "23" })));
  act(() => {
    if (event === "focus") { focusManager.setFocused(false); focusManager.setFocused(true); }
    else { onlineManager.setOnline(false); onlineManager.setOnline(true); }
  });
  await advance();
  expect(get).toHaveBeenCalledTimes(2);
  expect(result.current.data?.available).toBe("23");
  expect(result.current.error).toBeNull();
  await advance(180_000);
  expect(get).toHaveBeenCalledTimes(2);
});

it.each([
  ["focus", "pending"], ["reconnect", "pending"],
  ["focus", 404], ["reconnect", 404],
  ["focus", 403], ["reconnect", 403],
] as const)("resets before one deduplicated %s read after an expired %s activation with a pre-mounted client", async (event, initial) => {
  const error = initial === "pending" ? null : new ApiError(initial, { error: "unavailable", error_code: -1, message: "Unavailable" });
  if (error) get.mockRejectedValue(error);
  else get.mockResolvedValue(pending());
  const { result } = renderHook(() => ({ first: useBillingWallet(), second: useBillingWallet() }), { wrapper });
  await advance(150_000);
  expect(result.current.first.error).toBe(error);
  const calls = get.mock.calls.length;
  get.mockResolvedValue(ready());
  act(() => {
    if (event === "focus") { focusManager.setFocused(false); focusManager.setFocused(true); }
    else { onlineManager.setOnline(false); onlineManager.setOnline(true); }
  });
  await advance();
  expect(get).toHaveBeenCalledTimes(calls + 1);
  expect(result.current.first.readiness?.status).toBe("ready");
  expect(result.current.first.error).toBeNull();
  expect(result.current.second.data?.available).toBe("0");
  await advance(150_000);
  expect(get).toHaveBeenCalledTimes(calls + 1);
});

it.each([403, 404])("keeps HTTP %s truthful without spurious retries after focus recovery", async status => {
  const error = new ApiError(status, { error: "unavailable", error_code: -1, message: "Unavailable" });
  get.mockRejectedValue(error);
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(150_000);
  expect(result.current.error).toBe(error);
  act(() => { focusManager.setFocused(false); focusManager.setFocused(true); });
  await advance(150_000);
  expect(result.current.error).toBe(error);
  expect(get).toHaveBeenCalledTimes(2);
});

it("recovers an initially offline activation after the cached window expires", async () => {
  onlineManager.setOnline(false);
  get.mockResolvedValue(ready());
  const { result } = renderHook(() => useBillingWallet(), { wrapper });
  await advance(150_000);
  expect(get).not.toHaveBeenCalled();
  act(() => onlineManager.setOnline(true));
  await advance();
  expect(get).toHaveBeenCalledTimes(1);
  expect(result.current.data?.available).toBe("0");
  expect(result.current.error).toBeNull();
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
