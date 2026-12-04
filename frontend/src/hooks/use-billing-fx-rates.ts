import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { z } from "zod";
import { api } from "@/lib/api-client";
import {
  fxRateSchema,
  createFxRateSchema,
  correctFxRateSchema,
  rederiveFxSchema,
} from "@/schemas/billing-fx-rates";

const key = ["admin", "billing", "fx-rates"];
export function useBillingFxRates() {
  return useQuery({
    queryKey: key,
    queryFn: async () =>
      fxRateSchema.array().parse(await api.get("/admin/billing/fx-rates")),
  });
}
type Change =
  | { action: "create"; body: z.infer<typeof createFxRateSchema> }
  | {
      action: "supersede";
      id: string;
      body: z.infer<typeof correctFxRateSchema>;
    }
  | { action: "rederive"; body: z.infer<typeof rederiveFxSchema> };
export function useChangeBillingFxRate() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async (input: Change) => {
      if (input.action === "create")
        return {
          rate: fxRateSchema.parse(
            await api.post(
              "/admin/billing/fx-rates",
              createFxRateSchema.parse(input.body),
            ),
          ),
        };
      if (input.action === "supersede")
        return z
          .object({
            superseded_rate_id: z.string(),
            replacement_rate: fxRateSchema,
            affected_snapshot_invoice_ids: z.array(z.string()),
          })
          .parse(
            await api.post(
              `/admin/billing/fx-rates/${encodeURIComponent(input.id)}/supersede`,
              correctFxRateSchema.parse(input.body),
            ),
          );
      return {
        completed_invoice_ids: z
          .string()
          .array()
          .parse(
            await api.post(
              "/admin/billing/fx-snapshots/rederive",
              rederiveFxSchema.parse(input.body),
            ),
          ),
      };
    },
    onSuccess: () => {
      void client.invalidateQueries({ queryKey: key });
      void client.invalidateQueries({ queryKey: ["billing", "invoices"] });
    },
  });
}
