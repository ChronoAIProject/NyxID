import { z } from "zod";
import {
  automationIdSchema,
  automationInstantSchema,
} from "../../features/automations/automationContracts";
import { localizedError } from "../../i18n/localizedError";
import type { RequestOptions } from "./authenticatedTransport";

const deliverySchema = z.object({
  event_id: z.string().min(1).max(128),
  status: z.enum(["pending", "delivered", "failed"]),
  attempts: z.number().int().nonnegative(),
  last_status_code: z.number().int().nullable(),
  replay_available: z.boolean(),
  created_at: automationInstantSchema,
  updated_at: automationInstantSchema,
});

const historySchema = z.object({
  deliveries: z.array(deliverySchema).max(100),
  webhook: z
    .object({
      trigger_label: z.string(),
      destination_origin: z.string().min(1),
      revision: z.number().int(),
      can_redeliver: z.boolean(),
    })
    .nullish(),
  page: z.number().int().positive(),
  per_page: z.number().int().positive(),
  total: z.number().int().nonnegative(),
});

export type WebhookDelivery = z.infer<typeof deliverySchema>;
export type WebhookDeliveryHistory = z.infer<typeof historySchema>;

export function canReplayWebhookDelivery(
  history: WebhookDeliveryHistory,
  delivery: WebhookDelivery,
) {
  return (
    history.webhook?.can_redeliver === true &&
    delivery.replay_available &&
    delivery.status !== "pending"
  );
}

type JsonRequest = (path: string, options: RequestOptions) => Promise<unknown>;

export function createAutomationWebhookDeliveriesApi(request: JsonRequest) {
  return {
    async list(
      id: string,
      page: number,
      authorityGuard: () => void,
      signal?: AbortSignal,
    ) {
      const path = `/triggers/${automationIdSchema.parse(id)}/deliveries`;
      const result = historySchema.parse(
        await request(`${path}?page=${page}&per_page=20`, {
          authorityGuard,
          signal,
        }),
      );
      if (result.page !== page)
        throw localizedError("Could not load webhook deliveries.");
      return result;
    },
    async replay(
      id: string,
      delivery: WebhookDelivery,
      revision: number,
      authorityGuard: () => void,
    ) {
      const path = `/triggers/${automationIdSchema.parse(id)}/deliveries/replay`;
      const result = z.object({ delivery: deliverySchema }).parse(
        await request(path, {
          method: "POST",
          body: {
            event_id: delivery.event_id,
            expected_revision: revision,
            expected_attempts: delivery.attempts,
          },
          authorityGuard,
          retryOnAuthFailure: false,
        }),
      );
      if (result.delivery.event_id !== delivery.event_id)
        throw localizedError("Could not confirm the replay result.");
      return result.delivery;
    },
  };
}
