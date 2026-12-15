import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import {
  type ChainVerificationResponse,
  chainVerificationResponseSchema,
  modelAttemptPageSchema,
} from "@/schemas/admin-chain-verification";

const CHAIN_VERIFICATION_KEY = ["admin", "chain-verification"] as const;
const MODEL_ATTEMPTS_PATH = "/admin/billing/model-attempts";

export function useModelAttempts() {
  return useInfiniteQuery({
    queryKey: [...CHAIN_VERIFICATION_KEY, "model-attempts"],
    initialPageParam: null as string | null,
    queryFn: async ({ pageParam }) => {
      const query = pageParam ? `?cursor=${encodeURIComponent(pageParam)}` : "";
      return modelAttemptPageSchema.parse(await api.get<unknown>(MODEL_ATTEMPTS_PATH + query));
    },
    getNextPageParam: (page) => page.next_cursor,
    refetchInterval: 60_000,
  });
}

export function useWriteOffModelAttempt() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: ({ id, reason }: { id: string; reason: string }) =>
      api.post(`${MODEL_ATTEMPTS_PATH}/${encodeURIComponent(id)}/write-off`, { reason }),
    onSettled: () => client.invalidateQueries({ queryKey: CHAIN_VERIFICATION_KEY }),
  });
}

export function useChainVerification() {
  return useQuery({
    queryKey: CHAIN_VERIFICATION_KEY,
    queryFn: async (): Promise<ChainVerificationResponse> => {
      const raw = await api.get<unknown>("/admin/chain-verification");
      return chainVerificationResponseSchema.parse(raw);
    },
    refetchInterval: 60_000,
  });
}

export function useRunChainVerification() {
  const queryClient = useQueryClient();

  return useMutation({
    mutationFn: async (): Promise<ChainVerificationResponse> => {
      const raw = await api.post<unknown>("/admin/chain-verification/run");
      return chainVerificationResponseSchema.parse(raw);
    },
    onSuccess: (data) => {
      queryClient.setQueryData(CHAIN_VERIFICATION_KEY, data);
    },
  });
}
