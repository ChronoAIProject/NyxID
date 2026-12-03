import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { api } from "@/lib/api-client";
import {
  machineRuntimeBillingSchema,
  machineRuntimeRateSchema,
  stageMachineRuntimeRateSchema,
  type StageMachineRuntimeRate,
} from "@/schemas/machine-runtime-rates";

const key = ["admin", "billing", "runtime"] as const;
export function useMachineRuntimeRates() {
  return useQuery({
    queryKey: key,
    queryFn: async () =>
      machineRuntimeBillingSchema.parse(
        await api.get("/admin/billing/runtime"),
      ),
  });
}
export function useStageMachineRuntimeRate() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async (body: StageMachineRuntimeRate) =>
      machineRuntimeRateSchema.parse(
        await api.post(
          "/admin/billing/runtime/rates",
          stageMachineRuntimeRateSchema.parse(body),
        ),
      ),
    onSuccess: () => client.invalidateQueries({ queryKey: key }),
  });
}
export function useMachineRuntimeRateAction() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async ({
      id,
      action,
    }: {
      id: string;
      action: "resync" | "retire";
    }) => {
      const raw = await api.post(
        `/admin/billing/runtime/rates/${encodeURIComponent(id)}/${action}`,
        {},
      );
      return action === "resync"
        ? z.object({ synced: z.boolean(), rate_version: z.string() }).parse(raw)
        : z
            .object({
              retired: z.literal(true),
              rate_version: z.string(),
              historical_contracts_retained: z.literal(true),
            })
            .parse(raw);
    },
    onSuccess: () => client.invalidateQueries({ queryKey: key }),
  });
}
