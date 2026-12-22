import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/auth-store";
import { api, apiFetch } from "@/lib/api-client";
import { BILLING_WALLET_KEY, retryableWalletRead, useWalletReadiness, useBillingIdentityRevision } from "./use-wallet-readiness";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import {
  type BillingWalletResponse,
  type BillingProfile,
  type BillingProfileUpdate,
  billingProfileSchema,
  billingProfileUpdateSchema,
  type TopUpHistoryResponse,
  type BillingUsagePeriod,
  type BillingUsageResponse,
  type ProvisionBillingWalletRequest,
  type TopUpBillingRequest,
  type TopUpBillingResponse,
  billingWalletResponseSchema,
  currentBillSchema,
  usageInvoicesSchema,
  invoiceDownloadResponseSchema,
  topUpHistoryResponseSchema,
  billingUsageResponseSchema,
  topUpBillingResponseSchema,
} from "@/schemas/billing";

export function billingOwnerPath(path: string, ownerId?: string): string {
  return ownerId ? `${path}${path.includes("?") ? "&" : "?"}owner_id=${encodeURIComponent(ownerId)}` : path;
}
function ownerKey(key: readonly unknown[], ownerId?: string) {
  return ownerId ? [...key, { ownerId }] : key;
}

function checkedOwner<T extends { owner_id: string }>(data: T, ownerId?: string): T {
  if (ownerId && data.owner_id !== ownerId) throw new Error("The server did not return the selected organization's billing data. Retry shortly.");
  return data;
}

const BILLING_BILL_KEY = ["billing", "bill"] as const;
const BILLING_INVOICES_KEY = ["billing", "invoices"] as const;
export const BILLING_INVOICES_PAGE_SIZE = 10;
const BILLING_USAGE_KEY = ["billing", "usage"] as const;

export function billingUsagePath(
  period?: BillingUsagePeriod,
  bucket?: "day",
  ownerId?: string,
): string {
  const params = new URLSearchParams();
  if (period) params.set("period", period);
  if (bucket) params.set("bucket", bucket);
  if (ownerId) params.set("owner_id", ownerId);
  const query = params.toString();
  return query ? `/billing/usage?${query}` : "/billing/usage";
}

export function useBillingWallet(ownerId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  const personal = useWalletReadiness(userId, !ownerId);
  const organization = useQuery({
    queryKey: ownerKey([...BILLING_WALLET_KEY, userId, revision], ownerId),
    queryFn: async (): Promise<BillingWalletResponse | null> => {
      const response = await api.get<unknown>(billingOwnerPath("/billing/wallet", ownerId), { authorityGuard: billingActorGuard(userId) });
      const wallet = billingWalletResponseSchema.nullable().parse(response);
      return wallet === null ? null : checkedOwner(wallet, ownerId);
    },
    enabled: Boolean(ownerId && userId),
    retry: false,
    refetchInterval: 30_000,
    refetchIntervalInBackground: false,
  });
  return ownerId
    ? { ...organization, readiness: undefined, automaticRefreshPaused: false }
    : { ...personal, readiness: personal.data, data: personal.error && !retryableWalletRead(personal.error) ? undefined : personal.data?.wallet };
}

function billingActorGuard(userId?: string) {
  const revision = getAssistantIdentityRevision();
  return () => {
    if (!userId || useAuthStore.getState().user?.id !== userId || getAssistantIdentityRevision() !== revision)
      throw new DOMException("Billing identity changed", "AbortError");
  };
}

export const BILLING_PROFILE_KEY = ["billing", "profile"] as const;
export function useBillingProfile(ownerId?: string, enabled = true) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: ownerKey([...BILLING_PROFILE_KEY, userId, revision], ownerId),
    queryFn: async () => checkedOwner(billingProfileSchema.parse(
      await api.get<unknown>(billingOwnerPath("/billing/profile", ownerId), { authorityGuard: billingActorGuard(userId) }),
    ), ownerId),
    enabled: enabled && Boolean(userId),
    retry: false,
  });
}
export function useUpdateBillingProfile(ownerId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (body: BillingProfileUpdate): Promise<BillingProfile> => {
      const profile = checkedOwner(billingProfileSchema.parse(
        await api.put<unknown>(billingOwnerPath("/billing/profile", ownerId), billingProfileUpdateSchema.parse(body)),
      ), ownerId);
      // Return the retained winner too, so callers never reset an editor from
      // an older acknowledgment after another editor has advanced the cache.
      return queryClient.setQueryData<BillingProfile>(ownerKey([...BILLING_PROFILE_KEY, userId, revision], ownerId), previous =>
        previous && previous.version > profile.version ? previous : profile)!;
    },
  });
}
export function useSyncBillingProfile(ownerId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  const queryClient = useQueryClient();
  return useMutation({
    onMutate: () => ({ actor: userId, revision }),
    mutationFn: async (): Promise<BillingProfile> => checkedOwner(
      billingProfileSchema.parse(await api.post<unknown>(billingOwnerPath("/billing/profile/sync", ownerId))), ownerId,
    ),
    onSuccess: (profile, _body, context) => queryClient.setQueryData<BillingProfile>(ownerKey([...BILLING_PROFILE_KEY, context?.actor, context?.revision], ownerId), previous =>
      previous && previous.version > profile.version ? previous : profile),
  });
}

export function useProvisionBillingWallet() {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  const queryClient = useQueryClient();
  return useMutation({
    onMutate: () => ({ actor: userId, revision }),
    mutationFn: async (
      body: ProvisionBillingWalletRequest = {},
    ): Promise<BillingWalletResponse> => {
      const response = await api.post<unknown>("/billing/wallet", body);
      return checkedOwner(billingWalletResponseSchema.parse(response), body.owner_id);
    },
    onSuccess: (wallet, body, context) => {
      // Only organizations use this UI action; personal readiness has its own
      // envelope and must never receive a legacy provisioning response.
      if (body?.owner_id) queryClient.setQueryData(ownerKey([...BILLING_WALLET_KEY, context?.actor, context?.revision], body.owner_id), wallet);
      void queryClient.invalidateQueries({ queryKey: BILLING_PROFILE_KEY });
      void queryClient.invalidateQueries({ queryKey: BILLING_USAGE_KEY });
      void queryClient.invalidateQueries({ queryKey: BILLING_BILL_KEY });
      void queryClient.invalidateQueries({ queryKey: BILLING_INVOICES_KEY });
    },
  });
}

export function useTopUpBilling() {
  const queryClient = useQueryClient();
  return useMutation({
    mutationFn: async (
      body: TopUpBillingRequest,
    ): Promise<TopUpBillingResponse> => {
      const response = await api.post<unknown>("/billing/topup", body);
      return checkedOwner(topUpBillingResponseSchema.parse(response), body.owner_id);
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: BILLING_WALLET_KEY });
      void queryClient.invalidateQueries({ queryKey: BILLING_USAGE_KEY });
      void queryClient.invalidateQueries({ queryKey: BILLING_BILL_KEY });
      void queryClient.invalidateQueries({ queryKey: BILLING_INVOICES_KEY });
    },
  });
}

export function useBillingUsage(
  period?: BillingUsagePeriod,
  bucket?: "day",
  ownerId?: string,
  { revalidate = false } = {},
) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: ownerKey(period
      ? [...BILLING_USAGE_KEY, userId, revision, period, ...(bucket ? [bucket] : [])]
      : [...BILLING_USAGE_KEY, userId, revision], ownerId),
    queryFn: async (): Promise<BillingUsageResponse> => {
      const response = await api.get<unknown>(billingUsagePath(period, bucket, ownerId), { authorityGuard: billingActorGuard(userId) });
      return checkedOwner(billingUsageResponseSchema.parse(response), ownerId);
    },
    // The Billing filter can rewrite the URL once this report settles.
    ...(revalidate ? { staleTime: 0, refetchOnMount: "always" as const } : {}),
    refetchInterval: (query) => query.state.data?.totals.funding_pending ? 10_000 : false,
    enabled: Boolean(userId),
  });
}

export const BILLING_TOPUPS_KEY = ["billing", "topups"] as const;

export function useTopUpHistory(page = 1, perPage = 10, period = "all", ownerId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: ownerKey([...BILLING_TOPUPS_KEY, userId, revision, page, perPage, period], ownerId),
    queryFn: async (): Promise<TopUpHistoryResponse> => {
      const response = await api.get<unknown>(
        billingOwnerPath(`/billing/topups?page=${page}&per_page=${perPage}&period=${encodeURIComponent(period)}`, ownerId),
        { authorityGuard: billingActorGuard(userId) },
      );
      return checkedOwner(topUpHistoryResponseSchema.parse(response), ownerId);
    },
    enabled: Boolean(userId),
    retry: false,
    placeholderData: (previous, query) => {
      const previousOwner = query?.queryKey.at(-1);
      const sameOwner = ownerId ? JSON.stringify(previousOwner) === JSON.stringify({ ownerId }) : typeof previousOwner !== "object";
      return sameOwner && query?.queryKey[2] === userId && query?.queryKey[3] === revision ? previous : undefined;
    },
  });
}

/** Authenticated blob download avoids opening a popup after asynchronous work. */
export async function downloadUsageInvoice(lagoInvoiceId: string, ownerId?: string): Promise<void> {
  const path = `/billing/invoices/${encodeURIComponent(lagoInvoiceId)}`;
  // This read never opts into creditsDenial: every PDF error is inline only.
  const response = await apiFetch(billingOwnerPath(`${path}/pdf`, ownerId));
  const blob = await response.blob();
  if (!response.headers.get("Content-Type")?.toLowerCase().startsWith("application/pdf"))
    throw new Error("The receipt could not be downloaded. Try again shortly.");
  const url = URL.createObjectURL(blob);
  const link = document.createElement("a");
  link.href = url;
  link.download = `invoice-${lagoInvoiceId}.pdf`;
  document.body.append(link);
  link.click();
  link.remove();
  setTimeout(() => URL.revokeObjectURL(url), 60_000);
}
/** Credit/top-up invoices keep their existing original-document endpoint. */
export async function openInvoiceReceipt(lagoInvoiceId: string, ownerId?: string): Promise<void> {
  const url = await originalInvoiceReceiptUrl(lagoInvoiceId, ownerId);
  window.open(url, "_blank", "noopener,noreferrer");
}
export async function originalInvoiceReceiptUrl(lagoInvoiceId: string, ownerId?: string): Promise<string> {
  const response = await api.get<unknown>(billingOwnerPath(`/billing/invoices/${encodeURIComponent(lagoInvoiceId)}/download`, ownerId));
  const { file_url } = invoiceDownloadResponseSchema.parse(response);
  const url = new URL(file_url);
  if (url.protocol !== "https:" && url.protocol !== "http:") throw new Error("The receipt could not be downloaded. Try again shortly.");
  return url.href;
}

export async function createStripePortal(ownerId?: string): Promise<string> {
  const response = await api.post<unknown>("/billing/stripe-portal", ownerId ? { owner_id: ownerId } : {});
  return invoiceDownloadResponseSchema.parse(response).file_url;
}

export async function openStripePurchaseDocument(orderId: string, ownerId?: string): Promise<void> {
  const response = await api.get<unknown>(
    billingOwnerPath(`/billing/topups/${encodeURIComponent(orderId)}/document`, ownerId),
  );
  const { file_url } = invoiceDownloadResponseSchema.parse(response);
  window.open(file_url, "_blank", "noopener,noreferrer");
}

export function useCurrentBill(enabled = true, ownerId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: ownerKey([...BILLING_BILL_KEY, userId, revision], ownerId),
    queryFn: async () =>
      checkedOwner(currentBillSchema.parse(await api.get<unknown>(billingOwnerPath("/billing/bill", ownerId), { authorityGuard: billingActorGuard(userId) })), ownerId),
    enabled: enabled && Boolean(userId),
    retry: false,
  });
}
export function useBillingInvoices(page = 1, enabled = true, ownerId?: string) {
  const userId = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: ownerKey([...BILLING_INVOICES_KEY, userId, revision, page], ownerId),
    queryFn: async () => {
      const params = new URLSearchParams({
        page: String(page),
        per_page: String(BILLING_INVOICES_PAGE_SIZE),
      });
      return checkedOwner(usageInvoicesSchema.parse(
        await api.get<unknown>(billingOwnerPath(`/billing/invoices?${params}`, ownerId), { authorityGuard: billingActorGuard(userId) }),
      ), ownerId);
    },
    enabled: enabled && Boolean(userId),
    retry: false,
  });
}
