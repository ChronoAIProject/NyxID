import { useEffect, createContext } from "react";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import { BILLING_WALLET_KEY, useBillingIdentityRevision } from "./use-wallet-readiness";

const creditStatus = z.object({
  level: z.enum(["sufficient", "low", "exhausted"]).nullable(),
  available: z.string().nullable(),
  own_key: z.boolean(),
  valid_for_ms: z.number().nonnegative(),
});
export type CreditStatus = z.infer<typeof creditStatus>;
export const CreditContext = createContext<CreditStatus | null | undefined>(undefined);

export function useCreditNotice(agentId?: string, conversationId?: string, model?: string, active = false) {
  const person = useAuthStore((state) => state.user?.id);
  const revision = useBillingIdentityRevision();
  const client = useQueryClient();
  const query = useQuery({
    queryKey: [...BILLING_WALLET_KEY, person, "assistant-credit", revision, agentId, conversationId, model],
    enabled: Boolean(person && agentId && (conversationId || model)) && !active && !model?.startsWith("nyxid/own-"),
    retry: false,
    gcTime: 0,
    refetchOnMount: "always",
    queryFn: async ({ signal }) => {
      const params = new URLSearchParams({ agent_id: agentId! });
      if (conversationId) params.set("conversation_id", conversationId);
      else params.set("model", model!);
      const started = Date.now();
      const value = creditStatus.nullable().parse(await api.get<unknown>(
        `/assistant/nyxagent/credit-notice?${params}`, { signal },
      ));
      if (!value) return null;
      const expires = started + value.valid_for_ms;
      return { ...value, expires, level: expires > Date.now() ? value.level : null };
    },
  });
  const expires = query.data?.expires;
  useEffect(() => {
    if (!expires || !query.isEnabled || !query.data?.level) return;
    const timer = window.setTimeout(() => {
      void client.invalidateQueries({ queryKey: [...BILLING_WALLET_KEY, person, "assistant-credit"] });
    }, Math.max(1000, expires - Date.now()));
    return () => window.clearTimeout(timer);
  }, [client, person, expires, query.isEnabled, query.data?.level]);
  const status = query.isEnabled && query.isSuccess && !query.isFetching ? query.data : null;
  return { person, status };
}
