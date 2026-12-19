import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { api } from "@/lib/api-client";
import { useAuthStore } from "@/stores/auth-store";
import type {
  ClosedOwnershipTransfer,
  IncomingOwnershipTransfer,
  OutgoingOwnershipTransfer,
  OwnershipResourceKind,
  OwnershipResource,
  OwnershipResourceList,
  OwnershipDestination,
  OwnershipTransferPreview,
  OwnershipTransferRequest,
  OwnershipTransferResult,
} from "@/types/ownership-transfers";

export function useOwnershipTransferPreview(
  kind: OwnershipResourceKind,
  id: string,
) {
  return useMutation({
    mutationFn: (newOwnerId: string | { new_owner_user_id: string; include_memory: boolean }) =>
      api.post<OwnershipTransferPreview>(`/ownership/${kind}/${id}/preview`, {
        ...(typeof newOwnerId === "string" ? { new_owner_user_id: newOwnerId } : newOwnerId),
      }),
  });
}

export function useOwnershipTransfer(kind: OwnershipResourceKind, id: string) {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (body: OwnershipTransferRequest) =>
      api.post<OwnershipTransferResult>(
        `/ownership/${kind}/${id}/transfer`,
        body,
      ),
    onSuccess: () => {
      for (const queryKey of [
        ["admin", "ownership"],
        ["ownership"],
        ["services"],
        ["provider-services"],
        ["catalog"],
        ["external-api-keys"],
        ["channel-bots"],
        ["channel-conversations"],
      ]) {
        void client.invalidateQueries({ queryKey });
      }
    },
  });
}

export function useOwnershipResources(
  kind: OwnershipResourceKind,
  search: string,
  offset: number,
  enabled: boolean,
) {
  return useQuery({
    queryKey: ["admin", "ownership", kind, search, offset],
    queryFn: () =>
      api.get<OwnershipResourceList>(
        `/admin/ownership/${kind}?${new URLSearchParams({ search, offset: String(offset) })}`,
      ),
    enabled,
  });
}

export function useOwnershipTransferAuthorization(
  kind: OwnershipResourceKind,
  id: string,
  actorId?: string,
) {
  return useQuery({
    queryKey: ["ownership", kind, id, "authorization", actorId],
    queryFn: () =>
      api.get<{ can_transfer: boolean; resource: OwnershipResource | null }>(
        `/ownership/${kind}/${id}/authorization`,
      ),
    enabled: Boolean(actorId) && Boolean(id),
  });
}

export function useOwnershipDestinations(
  kind: OwnershipResourceKind,
  id: string,
  page: number,
  search: string,
  ownerType: "person" | "org",
  enabled: boolean,
) {
  const actorId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: ["ownership", kind, id, "destinations", actorId, page, search, ownerType],
    queryFn: () =>
      api.get<{ users: readonly OwnershipDestination[]; total: number }>(
        `/ownership/${kind}/${id}/destinations?${new URLSearchParams({ user_type: ownerType, search, offset: String((page - 1) * 20) })}`,
      ),
    enabled: enabled && Boolean(actorId),
  });
}

export function useIncomingTransfers() {
  const actorId = useAuthStore((state) => state.user?.id);
  return useQuery({
    queryKey: ["ownership", "incoming", actorId],
    gcTime: 0,
    queryFn: () => api.get<IncomingOwnershipTransfer[]>("/ownership/incoming"),
  });
}

export function useOutgoingTransfers(kind?: OwnershipResourceKind, resourceId?: string) {
  const actorId = useAuthStore((state) => state.user?.id);
  return useInfiniteQuery({
    queryKey: ["ownership", "outgoing", actorId, kind, resourceId],
    enabled: Boolean(actorId),
    gcTime: 0,
    initialPageParam: "",
    queryFn: ({ pageParam }) => {
      const params = new URLSearchParams();
      if (kind) params.set("resource_kind", kind);
      if (resourceId) params.set("resource_id", resourceId);
      if (pageParam) params.set("cursor", pageParam);
      return api.get<{ items: OutgoingOwnershipTransfer[]; next_cursor: string | null }>(
        `/ownership/outgoing${params.size ? `?${params}` : ""}`,
      );
    },
    getNextPageParam: (page) => page.next_cursor,
    select: (data) => data.pages.flatMap((page) => page.items),
  });
}

export function useCloseTransfer(action: "decline" | "withdraw") {
  const client = useQueryClient();
  const direction = action === "decline" ? "incoming" : "outgoing";
  return useMutation({
    mutationFn: (invitation: string) =>
      api.post<ClosedOwnershipTransfer>(
        `/ownership/${direction}/${encodeURIComponent(invitation)}/${action}`,
        {},
      ),
    onSettled: () => client.invalidateQueries({ queryKey: ["ownership"] }),
  });
}

export function useAcceptTransfer() {
  const client = useQueryClient();
  return useMutation({
    mutationFn: (input: string | { id: string; grant_mappings: Record<string, string> }) =>
      api.post<OwnershipTransferResult>(`/ownership/incoming/${encodeURIComponent(typeof input === "string" ? input : input.id)}/accept`,
        typeof input === "string" ? {} : { grant_mappings: input.grant_mappings }),
    onSuccess: async () => {
      await Promise.all(["ownership", "catalog", "channel-bots", "services", "keys", "external-api-keys", "assistant", "nyxbot", "triggers"].map(
        (key) => client.invalidateQueries({ queryKey: [key] }),
      ));
    },
  });
}
