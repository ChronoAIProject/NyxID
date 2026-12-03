import { useBillingIdentityRevision } from "./use-wallet-readiness";
import { getAssistantIdentityRevision } from "@/lib/assistant/identity";
import { useQuery } from "@tanstack/react-query";
import { billingOwnerPath } from "@/hooks/use-billing";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import { billingBenefitsSchema } from "@/schemas/billing-credits";

export function useBillingBenefits(page: number, ownerId?: string) {
  const userId = useAuthStore((s) => s.user?.id);
  const revision = useBillingIdentityRevision();
  return useQuery({
    queryKey: ["billing", "credits", "benefits", userId, ownerId, page, revision],
    queryFn: async ({ signal }) => {
      const authorityGuard = () => {
        if (!userId || useAuthStore.getState().user?.id !== userId || getAssistantIdentityRevision() !== revision)
          throw new DOMException("Billing identity changed", "AbortError");
      };
      return billingBenefitsSchema.parse(
        await api.get(
          billingOwnerPath(`/billing/benefits?page=${page}`, ownerId),
          { signal, authorityGuard },
        ),
      );
    },
    enabled: Boolean(userId),
    placeholderData: (previous, query) =>
      query?.queryKey[3] === userId && query?.queryKey[4] === ownerId && query?.queryKey[6] === revision
        ? previous
        : undefined,
    retry: false,
    refetchInterval: 30_000,
    refetchIntervalInBackground: false,
  });
}
