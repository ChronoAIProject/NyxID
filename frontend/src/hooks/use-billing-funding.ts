import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import { ApiError } from "@/lib/api-error";
import { useBillingIdentityRevision } from "./use-wallet-readiness";
import { useAuthStore } from "@/stores/auth-store";
import {
  fundingLinkListSchema,
  fundingLinkSchema,
  transferListSchema,
  transferSchema,
  transferSourcesSchema,
} from "@/schemas/billing-funding";

const root = ["billing", "organization-funding"] as const;
export function useTransferSources(orgId: string, enabled: boolean) {
  const actor = useAuthStore(s => s.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: [...root, actor, revision, "sources", orgId],
    queryFn: async () =>
      transferSourcesSchema.parse(
        await api.get<unknown>(
          "/billing/transfers/sources?destination_org_id=" +
            encodeURIComponent(orgId),
        ),
      ),
    enabled,
    retry: false,
  });
}
export function useTransferHistory(orgId?: string, mineOnly = false, page = 1) {
  const actor = useAuthStore(s => s.user?.id);
  const revision = useBillingIdentityRevision();
  const query = orgId
    ? mineOnly
      ? "destination_org_id=" + encodeURIComponent(orgId) + "&mine_only=true"
      : "owner_id=" + encodeURIComponent(orgId)
    : "";
  return useQuery({
    queryKey: [...root, actor, revision, "transfers", orgId, mineOnly, page],
    queryFn: async () =>
      transferListSchema.parse(
        await api.get<unknown>(
          "/billing/transfers?period=all&page=" + page + "&" + query,
        ),
      ),
    refetchInterval: (query) =>
      query.state.data?.transfers.some((row) =>
        ["pending", "source_held", "provider_committed"].includes(row.status),
      )
        ? 2000
        : false,
    retry: false,
  });
}
export function useTransferReceipt(id?: string) {
  const actor = useAuthStore(s => s.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: [...root, actor, revision, "receipt", id],
    queryFn: async () =>
      transferSchema.parse(
        await api.get<unknown>(
          "/billing/transfers/" + encodeURIComponent(id ?? ""),
        ),
      ),
    enabled: Boolean(id),
    refetchInterval: (query) => {
      const error = query.state.error;
      if (
        query.state.status === "error" &&
        error instanceof ApiError &&
        error.status >= 400 &&
        error.status < 500 &&
        error.status !== 408 &&
        error.status !== 429
      )
        return false;
      return ["pending", "source_held", "provider_committed"].includes(
        query.state.data?.status ?? "pending",
      )
        ? 2000
        : false;
    },
    retry: false,
  });
}
export function useSubmitTransfer() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (body: {
      destination_org_id: string;
      source_kind: "grant" | "wallet";
      source_grant_id?: string;
      amount: string;
      note?: string;
      idempotency_key: string;
    }) =>
      transferSchema.parse(await api.post<unknown>("/billing/transfers", body)),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["billing"] });
    },
  });
}
export function useFundingLinks(orgId?: string) {
  const actor = useAuthStore(s => s.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: [...root, actor, revision, "links", orgId],
    queryFn: async () =>
      fundingLinkListSchema.parse(
        await api.get<unknown>(
          "/billing/funding-links" +
            (orgId ? "?owner_id=" + encodeURIComponent(orgId) : ""),
        ),
      ),
    retry: false,
  });
}
export function useSaveFundingLink() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (input: {
      id?: string;
      action?: "attach" | "pause" | "resume" | "disconnect";
      body: Record<string, unknown>;
    }) => {
      const path =
        "/billing/funding-links" +
        (input.id ? "/" + encodeURIComponent(input.id) : "");
      if (input.action)
        return fundingLinkSchema.parse(
          await api.post<unknown>(path + "/" + input.action, input.body),
        );
      return fundingLinkSchema.parse(
        await (input.id
          ? api.put<unknown>(path, input.body)
          : api.post<unknown>(path, input.body)),
      );
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["billing"] });
    },
  });
}
