import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import { appAuthorizationSchema } from "@/schemas/machine-grants";
import { useAuthStore } from "@/stores/auth-store";
import type { ConsentListResponse, ConsentRevokeResponse } from "@/types/rbac";

export function useMyConsents() {
  const owner = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: ["consents", "me", owner],
    enabled: Boolean(owner),
    refetchInterval: 15_000,
    queryFn: async (): Promise<ConsentListResponse> => {
      const response = await api.get<ConsentListResponse>("/users/me/consents");
      return {
        consents: response.consents.map((consent) => ({
          ...consent,
          authorization: appAuthorizationSchema.safeParse(consent.authorization).data,
        })),
      };
    },
  });
}

export function useRevokeConsent() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (clientId: string): Promise<ConsentRevokeResponse> => {
      return api.delete<ConsentRevokeResponse>(
        `/users/me/consents/${clientId}`,
      );
    },
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: ["consents", "me"] });
    },
  });
}
