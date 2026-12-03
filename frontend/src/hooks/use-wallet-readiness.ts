import { useCallback, useEffect, useSyncExternalStore } from "react";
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
type RefreshWindow = {
  started: number;
  attempts: number;
  paused: boolean;
  active: number;
  primed: boolean;
  listeners: Set<() => void>;
  timer?: ReturnType<typeof setTimeout>;
  stopListening?: () => void;
};
// Observers share one active window; cached queries do not own an activation.
const windows = new WeakMap<object, RefreshWindow>();
function windowFor(query: object) {
  let window = windows.get(query);
  if (!window) {
    window = { started: 0, attempts: 0, paused: false, active: 0, primed: false, listeners: new Set() };
    windows.set(query, window);
  }
  return window;
}
function armWindow(query: Query, window: RefreshWindow) {
  clearTimeout(window.timer);
  if (!window.active) return;
  window.timer = setTimeout(() => {
    window.paused = true;
    // Budget expiry is not a transport failure. Revert an unfinished read to
    // its last observation (including any real error) and abort its transport.
    if (query.state.fetchStatus !== "idle") void query.cancel({ revert: true });
    window.listeners.forEach(listener => listener());
  }, Math.max(0, WINDOW_MS - (Date.now() - window.started)));
}
function restartWindow(query: Query, window = windowFor(query)) {
  window.started = Date.now();
  window.attempts = 0;
  window.paused = false;
  armWindow(query, window);
  window.listeners.forEach(listener => listener());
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
  if (window.paused || remaining <= 0) return false;
  const advice = error instanceof ApiError ? error.retryAfter : data?.retry_after_seconds;
  const seconds = Math.min(60, Math.max(5, advice ?? 5));
  const backoff = Math.min(60_000, 5_000 * 2 ** Math.min(Math.max(0, window.attempts - 1), 4));
  const delay = Math.max(seconds * 1000, backoff);
  return delay < remaining ? delay : false;
}

function prepareObservation(query: Query) {
  // A new read after a completed state (for example payment invalidation)
  // starts a new window; retries of a failed read retain the existing budget.
  const previous = query.state.data as BillingWalletReadiness | undefined;
  const window = windowFor(query);
  if (!window.active || window.paused || query.state.status === "success" && previous && !previous.retryable)
    restartWindow(query, window);
  if (!window.active) window.primed = query.isActive();
  window.attempts++;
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
      prepareObservation(query);
      const result = billingWalletReadinessSchema.parse(await readObservation(signal, authorityGuard, 15_000));
      authorityGuard();
      if (result.wallet && result.wallet.owner_id !== userId)
        throw new Error("The server returned a different billing owner.");
      return result;
    },
    retry: false,
    retryOnMount: false,
    staleTime: 0,
    refetchInterval: interval,
    refetchIntervalInBackground: false,
    refetchOnMount: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
  const query = client.getQueryCache().find({ queryKey })!;
  const paused = useSyncExternalStore(
    useCallback(listener => {
      const window = windowFor(query);
      window.listeners.add(listener);
      return () => { window.listeners.delete(listener); };
    }, [query]),
    useCallback(() => windows.get(query)?.paused ?? false, [query]),
    () => false,
  );
  useEffect(() => {
    if (!enabled || !userId) return;
    const window = windowFor(query);
    if (window.active++ === 0) {
      const primed = window.primed;
      window.primed = false;
      if (primed) armWindow(query, window);
      else restartWindow(query, window);
      const refresh = () => {
        if (!focusManager.isFocused() || !onlineManager.isOnline()) return;
        restartWindow(query, window);
        void client.refetchQueries({ queryKey: query.queryKey, exact: true }, { cancelRefetch: false });
      };
      // One handler per active query resets before fetching, independent of
      // QueryClient/provider subscription order and the number of observers.
      const focus = focusManager.subscribe(focused => { if (focused) refresh(); });
      const online = onlineManager.subscribe(connected => { if (connected) refresh(); });
      window.stopListening = () => { focus(); online(); };
      if (!primed) refresh();
    }
    return () => {
      if (--window.active === 0) {
        clearTimeout(window.timer);
        window.stopListening?.();
        window.stopListening = undefined;
        window.primed = false;
        void query.cancel({ revert: true });
      }
    };
  }, [client, enabled, userId, query]);
  const automaticRefreshPaused = paused && setupNeedsRefresh(observation.data, observation.error);
  return {
    ...observation,
    automaticRefreshPaused,
    refetch: (...args: Parameters<typeof observation.refetch>) => {
      restartWindow(query);
      return observation.refetch(...args);
    },
  };
}
