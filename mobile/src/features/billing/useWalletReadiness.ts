import { useCallback, useEffect, useRef, useState } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { billingApi } from "../../lib/api/billingApi";
import { ApiError } from "../../lib/api/ApiError";
import { getAuthEpoch } from "../../lib/auth/authEpoch";
import type { WalletReadiness } from "./billingContracts";
import type { BillingRead } from "./billingTransport";

export const SETUP_REFRESH_WINDOW_MS = 120_000;

export function setupRetryDelay(data: BillingRead<WalletReadiness> | undefined, error: unknown, attempt: number): number | undefined {
  let advice = 5_000;
  if (error) {
    if (!(error instanceof ApiError) || !(error.statusCode === 0 || error.statusCode === 408 || error.statusCode === 429 || error.statusCode >= 500)) return;
    advice = error.retryAfterMs ?? advice;
  } else {
    if (data?.kind !== "ready" || !data.data.retryable) return;
    advice = (data.data.retryAfterSeconds ?? 5) * 1_000;
  }
  if (!Number.isFinite(advice)) advice = 5_000;
  return Math.min(60_000, Math.max(5_000, advice, 5_000 * 2 ** Math.min(attempt, 4)));
}

// A stalled observation must also leave the loading state. Abort propagates to
// the actual HTTP read; no setup mutation or provider request is sent here.
async function observe(signal: AbortSignal) {
  const controller = new AbortController();
  let rejectAbort: (reason: Error) => void;
  const cancelled = new Promise<never>((_, reject) => { rejectAbort = reject; });
  const abort = () => {
    rejectAbort(Object.assign(new Error("Request cancelled"), { name: "AbortError" }));
    controller.abort();
  };
  signal.addEventListener("abort", abort, { once: true });
  if (signal.aborted) abort();
  let timer: ReturnType<typeof setTimeout>;
  try {
    return await Promise.race([
      cancelled,
      billingApi.readiness(controller.signal),
      new Promise<never>((_, reject) => {
        timer = setTimeout(() => {
          reject(new ApiError({ statusCode: 408, errorKey: "request_timeout", errorCode: 0, message: "Readiness observation timed out" }));
          controller.abort();
        }, 15_000);
      }),
    ]);
  } finally {
    clearTimeout(timer!);
    signal.removeEventListener("abort", abort);
  }
}

/** One bounded setup-read loop per active screen/person; Query owns requests. */
export function useWalletReadiness(active: boolean, epoch: number) {
  const client = useQueryClient();
  const query = useQuery({
    queryKey: ["workspace", "billing", epoch, "readiness"],
    queryFn: ({ signal }) => {
      if (getAuthEpoch() !== epoch) throw new Error("auth_session_changed");
      return observe(signal);
    },
    enabled: active, retry: false, staleTime: 0,
    refetchOnWindowFocus: false, refetchOnReconnect: false,
  });
  const window = useRef({ epoch, start: Date.now(), attempt: 0 });
  const [revision, setRevision] = useState(0);
  const [exhaustion, setExhaustion] = useState<number>();
  const reset = useCallback(() => {
    window.current = { epoch, start: Date.now(), attempt: 0 };
    setExhaustion(undefined);
    setRevision((value) => value + 1);
  }, [epoch]);
  useEffect(() => {
    if (active) reset();
  }, [active, reset]);
  useEffect(() => {
    if (!active) void client.cancelQueries({ queryKey: ["workspace", "billing", epoch, "readiness"] });
  }, [active, epoch, client]);
  useEffect(() => () => {
    void client.cancelQueries({ queryKey: ["workspace", "billing", epoch, "readiness"] });
  }, [epoch, client]);
  const delay = setupRetryDelay(query.data, query.isError ? query.error : undefined, window.current.attempt);
  useEffect(() => {
    if (!active || query.isFetching || delay === undefined || exhaustion === epoch) return;
    const remaining = SETUP_REFRESH_WINDOW_MS - (Date.now() - window.current.start);
    const timer = setTimeout(() => {
      if (getAuthEpoch() !== epoch) return;
      if (delay >= remaining) {
        setExhaustion(epoch);
        return;
      }
      window.current.attempt++;
      void query.refetch();
    }, Math.max(0, Math.min(delay, remaining)));
    return () => clearTimeout(timer);
  }, [active, epoch, query.isFetching, query.dataUpdatedAt, query.errorUpdatedAt, query.refetch, delay, exhaustion, revision]);
  return { query, reset, exhausted: exhaustion === epoch && delay !== undefined };
}
