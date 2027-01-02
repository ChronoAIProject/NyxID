import { useEffect, useRef } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api, ApiError } from "@/lib/api-client";
import { offerListSchema, offerViewSchema } from "@/schemas/credit-offers";
import { useMfaStepUp } from "./use-mfa-step-up";
import { useAuthStore } from "@/stores/auth-store";
import {
  BILLING_WALLET_KEY,
  useBillingIdentityRevision,
} from "./use-wallet-readiness";

const listKey = ["credit-offers"] as const;

export function useCreditOffers(enabled = true) {
  const revision = useBillingIdentityRevision();
  const loading = useAuthStore((s) => s.isLoading);
  const query = useQuery({
    queryKey: [...listKey, revision],
    enabled: enabled && !loading,
    retry: false,
    staleTime: 0,
    gcTime: 0,
    refetchOnWindowFocus: false,
    queryFn: async ({ signal }) => {
      try {
        return offerListSchema.parse(
          await api.get("/billing/offers", { signal }),
        );
      } catch (error) {
        if (error instanceof ApiError && error.status === 404)
          return { enabled: false, refills: false, items: [] };
        throw error;
      }
    },
  });
  const pending = query.isPending || !query.isFetchedAfterMount;
  return {
    data:
      !pending && query.isEnabled && query.isSuccess ? query.data : undefined,
    isPending: pending,
    isError: query.isError,
  };
}

export function offerErrorReason(error: unknown) {
  const details = error instanceof ApiError && error.errorResponse.details;
  return details && typeof details === "object" && "reason" in details
    ? details.reason
    : undefined;
}

function busy(error: unknown): error is ApiError {
  return (
    error instanceof ApiError &&
    (error.status === 429 || offerErrorReason(error) === "busy")
  );
}

export function useCreditOffer(id: string) {
  const client = useQueryClient();
  const revision = useBillingIdentityRevision();
  const loading = useAuthStore((s) => s.isLoading);
  const key = ["credit-offer", id, revision] as const;
  const path = `/billing/offers/${id}`;
  const read = async (response: Promise<unknown>) => {
    const view = offerViewSchema.parse(await response);
    if (view.id !== id) throw new Error("Unexpected offer");
    return view;
  };
  const offer = useQuery({
    queryKey: key,
    enabled: !loading,
    queryFn: () => read(api.get(path)),
    retry: (count, error) => count < 3 && busy(error),
    retryDelay: (_, error) =>
      busy(error) ? (error.retryAfter ?? 5) * 1000 : 0,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
    refetchOnMount: "always",
    gcTime: 0,
    refetchInterval: (query) =>
      query.state.data?.receipt?.pending &&
      !(
        query.state.error instanceof ApiError &&
        query.state.error.status === 404
      )
        ? busy(query.state.error)
          ? (query.state.error.retryAfter ?? 5) * 1000
          : 3000
        : false,
  });

  const receipt = offer.data?.receipt;
  useEffect(() => {
    if (!receipt) return;
    void client.invalidateQueries({ queryKey: listKey, refetchType: "none" });
    if (!receipt.pending) {
      void client.invalidateQueries({ queryKey: ["billing", "credits"] });
      void client.invalidateQueries({ queryKey: BILLING_WALLET_KEY });
    }
  }, [client, receipt]);

  const stepUp = useMfaStepUp(id);
  const inFlight = useRef(false);
  const claim = useMutation({
    retry: false,
    networkMode: "always",
    mutationFn: (version: number) =>
      read(api.post(`${path}/claim`, { version })),
    onSuccess: (view) => {
      client.setQueryData(key, view);
    },
    onError: async (error) => {
      if (busy(error)) return;
      const refresh = async () => {
        await offer.refetch();
      };
      if (!stepUp.handle(error, refresh)) await refresh();
    },
    onSettled: () => {
      inFlight.current = false;
    },
  });
  const { error, reset } = claim;
  useEffect(() => {
    if (!busy(error)) return;
    const timer = window.setTimeout(reset, (error.retryAfter ?? 5) * 1000);
    return () => window.clearTimeout(timer);
  }, [error, reset]);

  function submit() {
    if (
      inFlight.current ||
      offer.isFetching ||
      offer.isError ||
      busy(error) ||
      offer.data?.state !== "claimable"
    )
      return;
    inFlight.current = true;
    claim.mutate(offer.data.version);
  }

  return {
    offer,
    claim,
    submit,
    verification: stepUp.prompt,
    waiting: busy(error) || busy(offer.failureReason),
  };
}
