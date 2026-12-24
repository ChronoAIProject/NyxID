import { useQuery, useQueryClient } from "@tanstack/react-query";
import { api, apiClient } from "@/lib/api-client";
import type { PublicConfig } from "@/types/api";

/**
 * `enabled` lets callers skip the fetch when the config is not needed
 * (e.g. telemetry-declined sessions that have no other reason to read
 * /public/config). Default `true` preserves behavior for existing
 * consumers (settings, auth-flow, MCP tabs).
 */
export const publicConfigKey = ["public-config"] as const;
export const analyticsConfigKey = ["public-config", "analytics"] as const;

export function usePublicConfig(options?: {
  enabled?: boolean;
  refetchInterval?: number;
  analyticsOnly?: boolean;
}) {
  const client = useQueryClient();
  const optional = options?.analyticsOnly === true;
  return useQuery({
    // Keep the optional request's error handling independent of product consumers.
    queryKey: optional ? analyticsConfigKey : publicConfigKey,
    queryFn: () => optional
      ? apiClient<PublicConfig>("/public/config", { analyticsOnly: true })
      : api.get<PublicConfig>("/public/config"),
    ...(optional && {
      initialData: () => client.getQueryData<PublicConfig>(publicConfigKey),
      initialDataUpdatedAt: () => client.getQueryState(publicConfigKey)?.dataUpdatedAt,
    }),
    staleTime: 30_000,
    enabled: options?.enabled ?? true,
    refetchInterval: options?.refetchInterval,
  });
}
