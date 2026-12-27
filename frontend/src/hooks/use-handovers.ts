import { useInfiniteQuery, useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useAuthStore } from "@/stores/auth-store";
import { api } from "@/lib/api-client";
import type { HandoverManifest, HandoverReceipt } from "@/types/ownership-transfers";

interface Choice {
  readonly kind: "specialist" | "connection" | "automation" | "channel_bot";
  readonly id: string;
  readonly name: string;
}

export interface Selection {
  new_owner_user_id: string;
  specialists: Record<string, boolean>;
  connections: string[];
  channel_bots: string[];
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

export interface ReviewedScope {
  operations: { rule: { method: string; path_template: string }; inputs?: unknown }[];
}

interface Review {
  owner: string;
  version: string;
  slug: string;
  grants: {
    specialist: string;
    guest_level: "read" | "use" | "all";
    operations: ReviewedScope | null;
    guest_operations: ReviewedScope | null;
  }[];
  automations: string[];
  dropped: string[];
  blocked_by: string | null;
  guest_policy_blocked: boolean;
  unsupported: boolean;
  choices: {
    id: string;
    version: string;
    key_label: string;
    endpoint_label: string;
    existing: { specialist: string; broader: boolean }[];
  }[];
}

export function useReconnect(invitation: string, slot: string) {
  const path = `receipts/${encodeURIComponent(invitation)}/${encodeURIComponent(slot)}`;
  const review = useHandoverQuery<Review>(path);
  const client = useQueryClient();
  const confirm = useMutation({
    mutationFn: async (body: { version: string; connection_id?: string }) => {
      const result = await api.post<{ connect_url: string | null }>(`/handovers/${path}`, body);
      if (result.connect_url) window.location.assign(result.connect_url);
    },
    onSuccess: () => client.invalidateQueries({ queryKey: ["ownership", "handovers", "receipts"] }),
  });
  return { review, confirm };
}

export interface Person {
  readonly id: string;
  readonly name: string;
}

export interface Takeover {
  readonly org: string;
  readonly source: Person;
}

interface Notice {
  readonly organization: string;
  readonly admin: string;
  readonly recipient: string;
  readonly outcome: string;
  readonly counts: Record<string, number>;
  readonly at: string;
}

function usePages<T>(path: string, enabled = true) {
  const actor = useAuthStore((state) => state.user?.id);
  const query = useInfiniteQuery({
    queryKey: ["ownership", "handovers", path, actor],
    initialPageParam: "",
    queryFn: ({ pageParam }) => api.get<{ items: T[]; next_cursor: string | null }>(
      path + (pageParam ? `?cursor=${encodeURIComponent(pageParam)}` : ""),
    ),
    getNextPageParam: (page) => page.next_cursor,
    enabled: Boolean(actor) && enabled,
    retry: false,
    gcTime: 0,
  });
  return { ...query, data: query.data?.pages.flatMap((page) => page.items) };
}

function departed(org: string) {
  return `/orgs/${encodeURIComponent(org)}/departed-members`;
}

export function useFormerMembers(org: string) {
  return usePages<Person>(departed(org));
}

export function useTakeoverHistory() {
  return usePages<Notice>("/handovers/history");
}

export function useHandoverDialog(takeover?: Takeover) {
  const client = useQueryClient();
  const base = takeover ? `${departed(takeover.org)}/${encodeURIComponent(takeover.source.id)}/handovers` : "/handovers";
  const personal = useHandoverQuery<Choice[]>("inventory", !takeover);
  const former = usePages<Choice>(`${base}/inventory`, !!takeover);
  const recipients = usePages<Person>(`${base}/recipients`, !!takeover);
  const preview = useMutation({
    mutationFn: (body: Selection) => api.post<HandoverManifest>(`${base}/preview`, takeover ? body : { ...body, channel_bots: undefined }),
  });
  const offer = useMutation({
    mutationFn: (body: { preview_id: string; expected_version: string; request_id: string }) =>
      api.post<{ invitation_id: string; pending: boolean }>(base, body),
    onSuccess: () => client.invalidateQueries({ queryKey: ["ownership"] }),
  });
  return { inventory: takeover ? former : personal, former, recipients, preview, offer };
}
