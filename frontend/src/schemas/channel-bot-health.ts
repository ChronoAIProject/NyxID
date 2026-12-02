import { z } from "zod";

const gatewayStateSchema = z.string();

/** Optional list/detail metadata; older servers and native gateways omit it. */
export const channelBotGatewaySchema = z.object({
  gateway_state: gatewayStateSchema.optional(),
});
export type ChannelBotGateway = z.infer<typeof channelBotGatewaySchema>;

export const discordIntakeSchema = z.object({
  receiving_side: z.string(),
  state: z.string(),
  code: z.string().nullable(),
  block_reason: z.string().nullable(),
  last_connection_failure: z.object({ code: z.string(), at: z.string() }).optional(),
  handed_over_at: z.string().nullable(),
  last_inbound_at: z.string().nullable(),
});

const errorSchema = z.object({
  code: z.string(),
  /** Stable failure code (`rate_limited`, `scopes_missing`, ...). */
  reason: z.string().nullable(),
  at: z.string(),
});

export const channelBotDiagnosticsSchema = z.object({
  last_inbound_outcome: z.object({ code: z.string(), at: z.string() }).nullish(),
  inbound_outcomes: z.record(z.string(), z.object({ count: z.number().int().nonnegative(), at: z.string() })).optional(),
  last_callback_challenge_at: z.string().nullish(),
  last_route_at: z.string().nullish(),
  last_route_result: z.string().nullish(),
  discord_gateway: z.object({
    state: gatewayStateSchema,
    reason: z.string().nullable(),
    updated_at: z.string(),
  }).optional(),
  last_inbound_at: z.string().nullable(),
  last_inbound_source: z.string().nullable(),
  last_outbound_at: z.string().nullable(),
  last_outbound_error: errorSchema.nullable(),
  last_outbound_notice: errorSchema.nullish(),
  last_webhook_at: z.string().nullable(),
  last_webhook_error: errorSchema.nullable(),
  subscription_state: z
    .object({
      registered: z.boolean(),
      checked_at: z.string(),
      last_error: z.string().nullable(),
    })
    .nullable(),
  consecutive_errors: z.number().int().nonnegative(),
  failure_reason: z.string().nullable(),
});
export type ChannelBotDiagnostics = z.infer<typeof channelBotDiagnosticsSchema>;

export const RECOMMENDED_ACTIONS = [
  "none",
  "reconnect",
  "resubscribe",
  "verify",
  "wait_rate_limit",
  "enable_billing",
  "contact_admin",
  "gateway",
] as const;

export const channelBotHealthSchema = z.object({
  answer_delivery: z.object({
    state: z.enum(["prepared", "confirmed", "rejected", "partial", "unconfirmed"]),
    reason: z.string(),
    settled_at: z.string().optional(),
  }).optional(),
  discord_intake: discordIntakeSchema.optional(),
  id: z.string(),
  platform: z.string(),
  label: z.string(),
  platform_bot_username: z.string(),
  user_id: z.string(),
  mode: z.enum(["webhook", "poll"]),
  status: z.string(),
  webhook_registered: z.boolean(),
  poll_error_count: z.number().int().nonnegative(),
  last_polled_at: z.string().nullable(),
  next_poll_at: z.string().nullable(),
  error: z.string().nullable(),
  recommended_action: z.enum(RECOMMENDED_ACTIONS),
  recommended_action_text: z.string(),
  recommendation_cause: z.enum(["gateway_configuration_required", "gateway_not_authenticated", "gateway_permission_required", "gateway_provider_not_registered", "gateway_rejected_request", "gateway_unavailable"]).nullable().optional(),
  /** NyxBot linkage evidence, omitted for bots without a NyxBot row. */
  nyxbot_status: z.string().optional(),
  nyxbot_setup_diagnostic: z.object({
    operation: z.enum(["configuration", "catalog_read", "create", "channel_update", "routing_update"]),
    outcome: z.enum(["not_sent", "rejected", "unknown"]),
    http_status: z.number().int().nullable(),
    field: z.string().nullable(),
    problem_code: z.enum(["invalid_request", "provider_rejected", "not_authenticated", "forbidden", "channel_not_found", "conflict", "rate_limited", "provider_unavailable", "provider_busy", "draining", "internal"]).nullish(),
  }).optional(),
  nyxbot_last_error: z.string().nullable().optional(),
  nyxbot_restore_state: z.string().optional(),
  /** Whether the caller may run the recovery action. */
  can_write: z.boolean(),
  diagnostics: channelBotDiagnosticsSchema,
});
export type ChannelBotHealth = z.infer<typeof channelBotHealthSchema>;
