import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import {
  sandboxPolicyPreviewSchema,
  sandboxPolicySchema,
  type SandboxPreviewRequest,
  type SandboxPublishRequest,
} from "@/schemas/sandbox-policies";

const key = (serviceId: string) =>
  ["admin", "billing", "sandbox-policies", serviceId] as const;
const path = (serviceId: string) =>
  `/admin/billing/services/${encodeURIComponent(serviceId)}/sandbox/policies`;

export function useSandboxPolicies(serviceId: string) {
  return useQuery({
    queryKey: key(serviceId),
    queryFn: async () =>
      sandboxPolicySchema.array().parse(await api.get(path(serviceId))),
    enabled: serviceId.length > 0,
  });
}

export function usePreviewSandboxPolicy(serviceId: string) {
  return useMutation({
    mutationFn: async (input: SandboxPreviewRequest) =>
      sandboxPolicyPreviewSchema.parse(
        await api.post(`${path(serviceId)}/preview`, input),
      ),
  });
}

export function usePublishSandboxPolicy(serviceId: string) {
  const client = useQueryClient();
  return useMutation({
    mutationFn: async (input: SandboxPublishRequest) =>
      sandboxPolicySchema.parse(await api.post(path(serviceId), input)),
    // After a refusal or a lost reply, the history shows what really exists.
    onSettled: () =>
      Promise.all([
        client.invalidateQueries({ queryKey: key(serviceId) }),
        client.invalidateQueries({
          queryKey: ["admin", "billing", "sandbox", serviceId],
        }),
      ]),
  });
}
