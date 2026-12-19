import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/auth-store";
import { api } from "@/lib/api-client";
import type { HandoverManifest, HandoverReceipt } from "@/types/ownership-transfers";

interface Choice {
  readonly kind: "specialist" | "connection" | "automation";
  readonly id: string;
  readonly name: string;
}

export interface Selection {
  new_owner_user_id: string;
  specialists: Record<string, boolean>;
  connections: string[];
  automations: string[];
  exclude: string[];
}

function useHandoverQuery<T>(path: string, enabled = true) {
  const actor = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: ["ownership", "handovers", path, actor],
    queryFn: () => api.get<T>(`/handovers/${path}`),
    enabled: Boolean(actor) && enabled,
    gcTime: 0,
  });
}

export function useHandoverAccess() {
  return useHandoverQuery<{ can_transfer: boolean }>("authorization");
}

export function useHandoverDetail(invitation: string, direction: "incoming" | "outgoing") {
  return useHandoverQuery<HandoverManifest>(`${direction}/${encodeURIComponent(invitation)}`);
}

export function useHandoverReceipts() {
  return useHandoverQuery<HandoverReceipt[]>("receipts");
}

export function useHandoverDialog() {
  const client = useQueryClient();
  const inventory = useHandoverQuery<Choice[]>("inventory");
  const preview = useMutation({
    mutationFn: (body: Selection) => api.post<HandoverManifest>("/handovers/preview", body),
  });
  const offer = useMutation({
    mutationFn: (body: { preview_id: string; expected_version: string; request_id: string }) =>
      api.post("/handovers", body),
    onSuccess: () => client.invalidateQueries({ queryKey: ["ownership"] }),
  });
  return { inventory, preview, offer };
}
