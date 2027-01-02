import { apiKeyRenewalSchema } from "@/schemas/api-keys";
import type { ApiKey } from "@/types/api";

export function agentKey(overrides: Partial<ApiKey> = {}): ApiKey {
  return {
    id: "key",
    name: "Agent",
    description: null,
    key_prefix: "test",
    scopes: "proxy",
    created_at: "2026-09-17T00:00:00Z",
    last_used_at: null,
    expires_at: null,
    is_active: true,
    state_version: 4,
    purpose: "general",
    allowed_service_ids: [],
    allowed_node_ids: [],
    allow_all_services: false,
    allow_all_nodes: false,
    allowed_services: [],
    allowed_nodes: [],
    platform: null,
    callback_url: null,
    rate_limit_per_second: null,
    rate_limit_burst: null,
    bindings_count: 0,
    ...overrides,
    ...apiKeyRenewalSchema.parse(overrides),
  };
}
