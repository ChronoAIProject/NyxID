import { useEffect, useSyncExternalStore } from "react";
import { focusManager, onlineManager, useQuery, useQueryClient, type Query } from "@tanstack/react-query";
import { api, ApiError } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import { billingWalletReadinessSchema, type BillingWalletReadiness } from "@/schemas/billing";
import { getAssistantIdentityRevision, subscribeAssistantIdentity } from "@/lib/assistant/identity";

export const BILLING_WALLET_KEY = ["billing", "wallet"] as const;
// Reuse the existing account-transition revision for cache ownership. The
// general auth revision also advances on same-account profile refreshes; those
// must preserve setup budgets and payment drafts. apiFetch retains that auth fence.
export function useBillingIdentityRevision() {
  return useSyncExternalStore(subscribeAssistantIdentity, getAssistantIdentityRevision, getAssistantIdentityRevision);
}
const WINDOW_MS = 120_000;
// The query owns the window, so another observer or render cannot restart it.
const windows = new WeakMap<object, { started: number; attempts: number }>();
function windowFor(query: object) {
  let window = windows.get(query);
  if (!window) {
    window = { started: Date.now(), attempts: 0 };
    windows.set(query, window);
  }
  return window;
}
export function retryableWalletRead(error: unknown): boolean {
  return error instanceof ApiError
    ? error.status >= 500 || error.status === 408 || error.status === 429
    : error instanceof TypeError;
}
function setupNeedsRefresh(data: BillingWalletReadiness | undefined, error: unknown) {
  return error ? retryableWalletRead(error) : data?.retryable === true;
}
function interval(query: Query<BillingWalletReadiness>) {
  const { data, error } = query.state;
  if (!focusManager.isFocused() || !onlineManager.isOnline() || !setupNeedsRefresh(data, error)) return false;
  const window = windowFor(query);
  const remaining = WINDOW_MS - (Date.now() - window.started);
  if (remaining <= 0) return false;
  const advice = error instanceof ApiError ? error.retryAfter : data?.retry_after_seconds;
  const seconds = Math.min(60, Math.max(5, advice ?? 5));
  const backoff = Math.min(60_000, 5_000 * 2 ** Math.min(Math.max(0, window.attempts - 1), 4));
  return Math.min(remaining, Math.max(seconds * 1000, backoff));
}

function observationDeadline(query: Query) {
  // A new read after a completed state (for example payment invalidation)
  // starts a new window; retries of a failed read retain the existing budget.
  const previous = query.state.data as BillingWalletReadiness | undefined;
  if (query.state.status === "success" && previous && !previous.retryable)
    windows.set(query, { started: Date.now(), attempts: 0 });
  const window = windowFor(query);
  const remaining = WINDOW_MS - (Date.now() - window.started);
  if (remaining <= 0) throw new TypeError("Wallet observation window expired");
  window.attempts++;
  return Math.min(15_000, remaining);
}

/** Bound only this observation, including a transport that ignores cancellation. */
async function readObservation(signal: AbortSignal, authorityGuard: () => void, milliseconds: number) {
  const controller = new AbortController();
  let timer: ReturnType<typeof setTimeout> | undefined;
  let cancel = () => {};
  const deadline = new Promise<never>((_, reject) => {
    cancel = () => {
      controller.abort();
      reject(new DOMException("Billing read cancelled", "AbortError"));
    };
    signal.addEventListener("abort", cancel, { once: true });
    timer = setTimeout(() => {
      controller.abort();
      reject(new TypeError("Wallet observation timed out"));
    }, milliseconds);
  });
  try {
    authorityGuard();
    if (signal.aborted) { cancel(); return await deadline; }
    return await Promise.race([
      api.get<unknown>("/billing/wallet/readiness", { signal: controller.signal, authorityGuard: () => {
        authorityGuard();
        if (controller.signal.aborted) throw new DOMException("Billing read cancelled", "AbortError");
      } }),
      deadline,
    ]);
  } finally {
    clearTimeout(timer);
    signal.removeEventListener("abort", cancel);
  }
}

export function useWalletReadiness(userId: string | undefined, enabled: boolean) {
  const client = useQueryClient();
  // AuthStore advances this established revision on transitions, including A → B → A.
  const revision = useBillingIdentityRevision();
  const queryKey = [...BILLING_WALLET_KEY, userId, "readiness", revision] as const;
  const observation = useQuery({
    queryKey,
    enabled: enabled && Boolean(userId),
    queryFn: async ({ signal }) => {
      const authorityGuard = () => {
        if (!userId || useAuthStore.getState().user?.id !== userId || getAssistantIdentityRevision() !== revision)
          throw new DOMException("Billing identity changed", "AbortError");
      };
      const query = client.getQueryCache().find({ queryKey })!;
      const result = billingWalletReadinessSchema.parse(await readObservation(signal, authorityGuard, observationDeadline(query)));
      authorityGuard();
      if (result.wallet && result.wallet.owner_id !== userId)
        throw new Error("The server returned a different billing owner.");
      return result;
    },
    retry: false,
    staleTime: 0,
    refetchInterval: interval,
    refetchIntervalInBackground: false,
    refetchOnWindowFocus: true,
    refetchOnReconnect: true,
  });
  useEffect(() => {
    if (!enabled || !userId) return;
    const restart = () => {
      if (!focusManager.isFocused() || !onlineManager.isOnline()) return;
      const query = client.getQueryCache().find({ queryKey: [...BILLING_WALLET_KEY, userId, "readiness", revision] });
      if (query) windows.set(query, { started: Date.now(), attempts: 0 });
    };
    const focus = focusManager.subscribe(focused => { if (focused) restart(); });
    const online = onlineManager.subscribe(connected => { if (connected) restart(); });
    return () => { focus(); online(); };
  }, [client, enabled, userId, revision]);
  const query = client.getQueryCache().find({ queryKey });
  const window = query && windows.get(query);
  const automaticRefreshPaused = Boolean(window && setupNeedsRefresh(observation.data, observation.error) &&
    Math.max(observation.dataUpdatedAt, observation.errorUpdatedAt) - window.started >= WINDOW_MS);
  return {
    ...observation,
    automaticRefreshPaused,
    refetch: (...args: Parameters<typeof observation.refetch>) => {
      if (query) windows.set(query, { started: Date.now(), attempts: 0 });
      return observation.refetch(...args);
    },
  };
}
